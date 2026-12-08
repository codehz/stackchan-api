//! Feetech SCS UART packets (write/read, EEPROM lock, drain).

use embassy_time::{Duration, with_timeout};
use embedded_io_async::{Read, Write};
use esp_hal::Async;
use esp_hal::uart::Uart;

use super::{MotionError, RAW_MAX};

const ADDR_MIN_ANGLE_LIMIT: u8 = 9;
const ADDR_TORQUE_ENABLE: u8 = 40;
const ADDR_GOAL_POSITION: u8 = 42;
pub(super) const ADDR_GOAL_TIME: u8 = 44;
const ADDR_LOCK: u8 = 48;
const ADDR_RESPONSE_LEVEL: u8 = 8;
pub(super) const ADDR_PRESENT_POSITION: u8 = 56;

const INSTR_READ: u8 = 0x02;
const INSTR_WRITE: u8 = 0x03;

const RESPONSE_TIMEOUT_MS: u64 = 20;
const DRAIN_AFTER_WRITE_MS: u64 = 6;
const DRAIN_AFTER_EEPROM_MS: u64 = 30;

pub(super) struct Bus {
    uart: Uart<'static, Async>,
}

struct Response {
    data: [u8; 14],
    len: usize,
}

impl Bus {
    pub(super) fn new(uart: Uart<'static, Async>) -> Self {
        Self { uart }
    }

    pub(super) async fn configure_servo(&mut self, id: u8) -> Result<(), MotionError> {
        self.set_response_level(id, 1).await?;
        self.set_position_mode(id).await?;
        self.write_byte(id, ADDR_TORQUE_ENABLE, 1).await
    }

    pub(super) async fn set_position_mode(&mut self, id: u8) -> Result<(), MotionError> {
        self.write_byte(id, ADDR_LOCK, 0).await?;
        self.write_memory(
            id,
            ADDR_MIN_ANGLE_LIMIT,
            &[0x00, 0x00, (RAW_MAX >> 8) as u8, (RAW_MAX & 0xFF) as u8],
        )
        .await?;
        self.write_byte(id, ADDR_LOCK, 1).await?;
        self.drain(DRAIN_AFTER_EEPROM_MS).await;
        Ok(())
    }

    pub(super) async fn set_pwm_mode(&mut self, id: u8) -> Result<(), MotionError> {
        self.write_byte(id, ADDR_LOCK, 0).await?;
        self.write_memory(id, ADDR_MIN_ANGLE_LIMIT, &[0, 0, 0, 0])
            .await?;
        self.write_byte(id, ADDR_LOCK, 1).await?;
        self.drain(DRAIN_AFTER_EEPROM_MS).await;
        Ok(())
    }

    pub(super) async fn write_position(
        &mut self,
        id: u8,
        position: u16,
        time_ms: u16,
        speed: u16,
    ) -> Result<(), MotionError> {
        let mut data = [0u8; 6];
        data[0..2].copy_from_slice(&position.to_be_bytes());
        data[2..4].copy_from_slice(&time_ms.to_be_bytes());
        data[4..6].copy_from_slice(&speed.to_be_bytes());
        self.write_memory(id, ADDR_GOAL_POSITION, &data).await
    }

    async fn write_byte(&mut self, id: u8, address: u8, value: u8) -> Result<(), MotionError> {
        self.write_memory(id, address, &[value]).await
    }

    pub(super) async fn write_u16(
        &mut self,
        id: u8,
        address: u8,
        value: u16,
    ) -> Result<(), MotionError> {
        self.write_memory(id, address, &value.to_be_bytes()).await
    }

    async fn write_memory(&mut self, id: u8, address: u8, data: &[u8]) -> Result<(), MotionError> {
        let mut packet = [0u8; 20];
        packet[0] = 0xFF;
        packet[1] = 0xFF;
        packet[2] = id;
        packet[3] = (data.len() + 3) as u8;
        packet[4] = INSTR_WRITE;
        packet[5] = address;
        packet[6..6 + data.len()].copy_from_slice(data);
        let checksum_at = 6 + data.len();
        packet[checksum_at] = checksum(&packet[2..checksum_at]);

        self.uart
            .write_all(&packet[..=checksum_at])
            .await
            .map_err(|_| MotionError::Uart)?;
        Write::flush(&mut self.uart)
            .await
            .map_err(|_| MotionError::Uart)?;
        self.drain(DRAIN_AFTER_WRITE_MS).await;
        Ok(())
    }

    pub(super) async fn read_u16(&mut self, id: u8, address: u8) -> Result<u16, MotionError> {
        self.drain(2).await;
        let mut packet = [0xFF, 0xFF, id, 0x04, INSTR_READ, address, 0x02, 0];
        packet[7] = checksum(&packet[2..7]);
        self.uart
            .write_all(&packet)
            .await
            .map_err(|_| MotionError::Uart)?;
        Write::flush(&mut self.uart)
            .await
            .map_err(|_| MotionError::Uart)?;

        let response = with_timeout(
            Duration::from_millis(RESPONSE_TIMEOUT_MS),
            self.read_response(id),
        )
        .await
        .map_err(|_| MotionError::Timeout)??;
        if response.len < 2 {
            return Err(MotionError::Malformed([0; 4], response.len as u8));
        }
        Ok(u16::from_be_bytes([response.data[0], response.data[1]]))
    }

    async fn read_response(&mut self, id: u8) -> Result<Response, MotionError> {
        let mut header = [0u8; 4];
        let mut matched = 0;
        loop {
            let mut byte = [0u8; 1];
            self.uart
                .read_exact(&mut byte)
                .await
                .map_err(|_| MotionError::Uart)?;
            match matched {
                0 => {
                    if byte[0] == 0xFF {
                        header[0] = 0xFF;
                        matched = 1;
                    }
                }
                1 => {
                    if byte[0] == 0xFF {
                        header[1] = 0xFF;
                        matched = 2;
                    } else {
                        matched = 0;
                    }
                }
                2 => {
                    header[2] = byte[0];
                    matched = if byte[0] == id {
                        3
                    } else if byte[0] == 0xFF {
                        1
                    } else {
                        0
                    };
                }
                _ => {
                    header[3] = byte[0];
                    break;
                }
            }
        }

        let length = header[3] as usize;
        if !(2..=16).contains(&length) {
            return Err(MotionError::Malformed(header, length as u8));
        }
        let mut body = [0u8; 16];
        self.uart
            .read_exact(&mut body[..length])
            .await
            .map_err(|_| MotionError::Uart)?;
        let sum = header[2].wrapping_add(header[3]).wrapping_add(
            body[..length - 1]
                .iter()
                .fold(0u8, |sum, byte| sum.wrapping_add(*byte)),
        );
        if body[length - 1] != !sum {
            return Err(MotionError::Checksum);
        }
        let data_len = length - 2;
        let mut data = [0u8; 14];
        data[..data_len].copy_from_slice(&body[1..length - 1]);
        Ok(Response {
            data,
            len: data_len,
        })
    }

    async fn set_response_level(&mut self, id: u8, level: u8) -> Result<(), MotionError> {
        self.write_byte(id, ADDR_LOCK, 0).await?;
        self.write_byte(id, ADDR_RESPONSE_LEVEL, level).await?;
        self.write_byte(id, ADDR_LOCK, 1).await?;
        self.drain(DRAIN_AFTER_EEPROM_MS).await;
        Ok(())
    }

    async fn drain(&mut self, timeout_ms: u64) {
        let _ = with_timeout(Duration::from_millis(timeout_ms), async {
            let mut byte = [0u8; 1];
            loop {
                if embedded_io_async::Read::read(&mut self.uart, &mut byte)
                    .await
                    .is_err()
                {
                    return;
                }
            }
        })
        .await;
    }
}

fn checksum(bytes: &[u8]) -> u8 {
    !bytes.iter().fold(0u8, |sum, byte| sum.wrapping_add(*byte))
}
