//! Credential record in the `nvs` partition.
//!
//! The on-flash layout is private to this firmware; it is not ESP-IDF NVS
//! compatible and never coexists with factory NVS data:
//!
//! ```text
//! 0    magic "SCW1"
//! 4    ssid length (1-32)
//! 5    password length (8-63)
//! 6    ssid, 32 bytes, zero padded
//! 38   password, 63 bytes, zero padded
//! 101  CRC-32 (IEEE) of bytes 0..101
//! ```
//!
//! The record lives in the first sector of the NVS partition; every save
//! erases that sector first.

use esp_bootloader_esp_idf::partitions::{
    DataPartitionSubType, PARTITION_TABLE_MAX_LEN, PartitionType, read_partition_table,
};
use esp_hal::peripherals::FLASH;
use esp_storage::{FlashStorage, FlashStorageError};

pub const SSID_MAX: usize = 32;
pub const PASS_MIN: usize = 8;
pub const PASS_MAX: usize = 63;

const MAGIC: [u8; 4] = *b"SCW1";
const SSID_OFFSET: usize = 6;
const PASS_OFFSET: usize = SSID_OFFSET + SSID_MAX;
const CRC_OFFSET: usize = PASS_OFFSET + PASS_MAX;
const RECORD_LEN: usize = CRC_OFFSET + 4;
/// Sector-aligned write length; trailing bytes stay 0xFF (erased).
const RECORD_PADDED_LEN: usize = 108;
const SECTOR_SIZE: u32 = 4096;

#[derive(Debug)]
pub enum CredentialError {
    InvalidLength,
}

#[derive(Debug)]
pub enum StoreError {
    Flash(FlashStorageError),
    PartitionTable,
    NoNvsPartition,
    Corrupt,
}

impl From<FlashStorageError> for StoreError {
    fn from(error: FlashStorageError) -> Self {
        Self::Flash(error)
    }
}

/// Validated Wi-Fi station credentials.
pub struct Credentials {
    ssid: [u8; SSID_MAX],
    ssid_len: u8,
    password: [u8; PASS_MAX],
    password_len: u8,
}

impl Credentials {
    pub fn new(ssid: &[u8], password: &[u8]) -> Result<Self, CredentialError> {
        if ssid.is_empty() || ssid.len() > SSID_MAX {
            return Err(CredentialError::InvalidLength);
        }
        if password.len() < PASS_MIN || password.len() > PASS_MAX {
            return Err(CredentialError::InvalidLength);
        }

        let mut credentials = Self {
            ssid: [0; SSID_MAX],
            ssid_len: ssid.len() as u8,
            password: [0; PASS_MAX],
            password_len: password.len() as u8,
        };
        credentials.ssid[..ssid.len()].copy_from_slice(ssid);
        credentials.password[..password.len()].copy_from_slice(password);
        Ok(credentials)
    }

    pub fn ssid(&self) -> &[u8] {
        &self.ssid[..self.ssid_len as usize]
    }

    pub fn password(&self) -> &[u8] {
        &self.password[..self.password_len as usize]
    }

    fn from_record(record: &[u8; RECORD_PADDED_LEN]) -> Option<Self> {
        if record[..4] != MAGIC {
            return None;
        }
        let ssid_len = record[4] as usize;
        let password_len = record[5] as usize;
        if ssid_len == 0
            || ssid_len > SSID_MAX
            || password_len < PASS_MIN
            || password_len > PASS_MAX
        {
            return None;
        }
        if crc32(&record[..CRC_OFFSET]) != u32::from_le_bytes(record[CRC_OFFSET..RECORD_LEN].try_into().ok()?) {
            return None;
        }

        let mut credentials = Self {
            ssid: [0; SSID_MAX],
            ssid_len: ssid_len as u8,
            password: [0; PASS_MAX],
            password_len: password_len as u8,
        };
        credentials.ssid.copy_from_slice(&record[SSID_OFFSET..PASS_OFFSET]);
        credentials
            .password
            .copy_from_slice(&record[PASS_OFFSET..CRC_OFFSET]);
        Some(credentials)
    }

    fn to_record(&self) -> [u8; RECORD_PADDED_LEN] {
        let mut record = [0xFF; RECORD_PADDED_LEN];
        record[..4].copy_from_slice(&MAGIC);
        record[4] = self.ssid_len;
        record[5] = self.password_len;
        record[SSID_OFFSET..PASS_OFFSET].copy_from_slice(&self.ssid);
        record[PASS_OFFSET..CRC_OFFSET].copy_from_slice(&self.password);
        let crc = crc32(&record[..CRC_OFFSET]);
        record[CRC_OFFSET..RECORD_LEN].copy_from_slice(&crc.to_le_bytes());
        record
    }
}

/// Flash-backed credential store inside the `nvs` partition.
pub struct Store {
    flash: FlashStorage<'static>,
    offset: u32,
}

impl Store {
    /// Opens the store by locating the NVS partition in the partition table.
    pub fn open(flash: FLASH<'static>) -> Result<Self, StoreError> {
        let mut flash = FlashStorage::new(flash);

        // The partition table is parsed before any task starts; a static buffer
        // keeps the 3 KiB parse buffer off the main stack and in internal RAM
        // (flash reads run with the cache disabled).
        static mut TABLE: [u8; PARTITION_TABLE_MAX_LEN] = [0; PARTITION_TABLE_MAX_LEN];
        // SAFETY: `Store::open` is called once during boot, before tasks run.
        let table = unsafe { &mut *core::ptr::addr_of_mut!(TABLE) };
        let table = read_partition_table(&mut flash, table).map_err(|_| StoreError::PartitionTable)?;
        let entry = table
            .find_partition(PartitionType::Data(DataPartitionSubType::Nvs))
            .map_err(|_| StoreError::PartitionTable)?
            .ok_or(StoreError::NoNvsPartition)?;

        Ok(Self {
            flash,
            offset: entry.offset(),
        })
    }

    pub fn load(&mut self) -> Result<Option<Credentials>, StoreError> {
        let mut record = AlignedRecord::new();
        self.flash.read_nor(self.offset, &mut record.0)?;
        match Credentials::from_record(&record.0) {
            Some(credentials) => Ok(Some(credentials)),
            // Erased or never written: no credentials. A matching magic with
            // bad lengths/CRC is reported as corruption instead of being hidden.
            None if record.0[..4] != MAGIC => Ok(None),
            None => Err(StoreError::Corrupt),
        }
    }

    pub fn save(&mut self, credentials: &Credentials) -> Result<(), StoreError> {
        let record = AlignedRecord(credentials.to_record());
        self.flash
            .erase(self.offset, self.offset + SECTOR_SIZE)?;
        self.flash.write_nor(self.offset, &record.0)?;
        Ok(())
    }

    pub fn clear(&mut self) -> Result<(), StoreError> {
        self.flash
            .erase(self.offset, self.offset + SECTOR_SIZE)?;
        Ok(())
    }
}

#[repr(C, align(4))]
struct AlignedRecord([u8; RECORD_PADDED_LEN]);

impl AlignedRecord {
    fn new() -> Self {
        Self([0; RECORD_PADDED_LEN])
    }
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in bytes {
        crc ^= byte as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}
