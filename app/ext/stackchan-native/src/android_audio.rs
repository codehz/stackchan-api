//! Android audio glue: `ndk-context` for cpal's Oboe backend, and
//! `RECORD_AUDIO`.
//!
//! cpal (Oboe) reads the Java VM and a `Context` from `ndk_context`, which
//! NSH does not initialize. We build both from the runtime's own Java
//! objects:
//!
//! - the VM from `JNI_GetCreatedJavaVMs` in `libart.so` / `libnativehelper.so`;
//! - the activity from `NshView$Lifecycles.registered.views[0].getContext()`
//!   (the same objects `SystemUi.activity` unwraps), found from the UI
//!   thread where `FindClass` sees the app's class loader.
//!
//! All `ndk_context` work therefore runs as an NSH main-thread task; hop and
//! audio threads only test [`context_ready`]. `RECORD_AUDIO` is a runtime
//! permission (`nsh.json` `capabilities.webview.media` makes `nsh package`
//! declare it): the first PTT asks for it on the UI thread, and the media
//! watchdog retries capture on the next tick once it is granted.

use std::ffi::{c_char, c_void};
use std::sync::{LazyLock, OnceLock};

use jni::objects::{GlobalRef, JObject, JValue};
use jni::{JNIEnv, JavaVM};

/// `android.permission.RECORD_AUDIO`.
const RECORD_AUDIO: &str = "android.permission.RECORD_AUDIO";
/// Request code of the microphone prompt (never reported to AppActivity).
const REQUEST_CODE: i32 = 0x5343;
/// `PackageManager.PERMISSION_GRANTED`.
const PERMISSION_GRANTED: i32 = 0;

type GetCreatedJavaVms = unsafe extern "C" fn(
    *mut *mut jni::sys::JavaVM,
    jni::sys::jsize,
    *mut jni::sys::jsize,
) -> jni::sys::jint;

struct Vm(*mut jni::sys::JavaVM);
// SAFETY: the VM is process-wide and JNI_GetCreatedJavaVMs hands out a
// stable handle.
unsafe impl Send for Vm {}
unsafe impl Sync for Vm {}

static CONTEXT: OnceLock<GlobalRef> = OnceLock::new();
static READY: OnceLock<()> = OnceLock::new();

/// Whether cpal can start streams: `ndk_context` was initialized.
pub fn context_ready() -> Result<(), String> {
    READY
        .get()
        .map(|_| ())
        .ok_or_else(|| "Android audio context is not ready".to_owned())
}

/// Initializes `ndk_context` on the UI thread (idempotent).
pub fn warm() {
    queue(|| {
        if let Err(error) = init_context() {
            eprintln!("pcm: Android audio: {error}");
        }
    });
}

/// Asks for `RECORD_AUDIO` when PTT starts without it (idempotent).
pub fn ensure_microphone() {
    queue(|| {
        if let Err(error) = init_context() {
            eprintln!("pcm: Android audio: {error}");
            return;
        }
        match microphone_granted() {
            Ok(true) => {}
            Ok(false) => {
                if let Err(error) = request_microphone() {
                    eprintln!("pcm: microphone permission: {error}");
                }
            }
            Err(error) => eprintln!("pcm: microphone permission: {error}"),
        }
    });
}

/// Runs `task` after the next commit, on the Android UI thread.
fn queue(task: impl FnOnce() + Send + 'static) {
    let answer = nsh_core::element::run_on_main_thread(task);
    nsh_core::element::spawn(async move {
        let _ = answer.await;
    });
}

fn init_context() -> Result<(), String> {
    if READY.get().is_some() {
        return Ok(());
    }
    init()?;
    let _ = READY.set(());
    Ok(())
}

fn init() -> Result<(), String> {
    let vm_ptr = vm_ptr().ok_or_else(|| "no JavaVM".to_owned())?;
    let vm = java_vm(vm_ptr)?;
    let mut env = vm.attach_current_thread().map_err(err)?;
    let activity = find_activity(&mut env)?;
    let activity = env.new_global_ref(&activity).map_err(err)?;
    let handle = activity.as_obj().as_raw();
    let _ = CONTEXT.set(activity);
    // SAFETY: the VM and the global ref live for the process; this is the
    // single call, on the UI thread.
    unsafe { ndk_context::initialize_android_context(vm_ptr.cast(), handle.cast()) };
    Ok(())
}

/// `NshView$Lifecycles.registered.views[0].getContext()` unwrapped to an
/// `Activity`. UI thread: app classes resolve through `Native`'s loader.
fn find_activity<'local>(env: &mut JNIEnv<'local>) -> Result<JObject<'local>, String> {
    let lifecycles = env
        .find_class("com/longbridge/nsh/NshView$Lifecycles")
        .map_err(err)?;
    let registered = env
        .get_static_field(
            &lifecycles,
            "registered",
            "Lcom/longbridge/nsh/NshView$Lifecycles;",
        )
        .map_err(err)?
        .l()
        .map_err(err)?;
    if registered.as_raw().is_null() {
        return Err("NshView is not attached yet".to_owned());
    }
    let views = env
        .get_field(&registered, "views", "Ljava/util/ArrayList;")
        .map_err(err)?
        .l()
        .map_err(err)?;
    let count = env
        .call_method(&views, "size", "()I", &[])
        .map_err(err)?
        .i()
        .map_err(err)?;
    if count < 1 {
        return Err("no NshView".to_owned());
    }
    let view = env
        .call_method(&views, "get", "(I)Ljava/lang/Object;", &[JValue::Int(0)])
        .map_err(err)?
        .l()
        .map_err(err)?;
    let context = env
        .call_method(&view, "getContext", "()Landroid/content/Context;", &[])
        .map_err(err)?
        .l()
        .map_err(err)?;
    let system_ui = env.find_class("com/longbridge/nsh/SystemUi").map_err(err)?;
    let activity = env
        .call_static_method(
            &system_ui,
            "activity",
            "(Landroid/content/Context;)Landroid/app/Activity;",
            &[JValue::Object(&context)],
        )
        .map_err(err)?
        .l()
        .map_err(err)?;
    if activity.as_raw().is_null() {
        return Err("no Activity for the NshView".to_owned());
    }
    Ok(activity)
}

fn microphone_granted() -> Result<bool, String> {
    let vm = java_vm(vm_ptr().ok_or_else(|| "no JavaVM".to_owned())?)?;
    let mut env = vm.attach_current_thread().map_err(err)?;
    let context = CONTEXT
        .get()
        .ok_or_else(|| "no Android context".to_owned())?;
    let permission = env.new_string(RECORD_AUDIO).map_err(err)?;
    let result = env
        .call_method(
            context.as_obj(),
            "checkSelfPermission",
            "(Ljava/lang/String;)I",
            &[JValue::Object(&JObject::from(permission))],
        )
        .map_err(err)?
        .i()
        .map_err(err)?;
    Ok(result == PERMISSION_GRANTED)
}

fn request_microphone() -> Result<(), String> {
    let vm = java_vm(vm_ptr().ok_or_else(|| "no JavaVM".to_owned())?)?;
    let mut env = vm.attach_current_thread().map_err(err)?;
    let activity = CONTEXT
        .get()
        .ok_or_else(|| "no Android context".to_owned())?;
    let permission = env.new_string(RECORD_AUDIO).map_err(err)?;
    let permissions = env
        .new_object_array(1, "java/lang/String", JObject::null())
        .map_err(err)?;
    env.set_object_array_element(&permissions, 0, JObject::from(permission))
        .map_err(err)?;
    env.call_method(
        activity.as_obj(),
        "requestPermissions",
        "([Ljava/lang/String;I)V",
        &[
            JValue::Object(&JObject::from(permissions)),
            JValue::Int(REQUEST_CODE),
        ],
    )
    .map_err(err)?;
    Ok(())
}

fn java_vm(ptr: *mut jni::sys::JavaVM) -> Result<JavaVM, String> {
    // SAFETY: JNI_GetCreatedJavaVMs returned the process's live VM.
    unsafe { JavaVM::from_raw(ptr) }.map_err(|error| format!("JavaVM: {error}"))
}

fn err(error: jni::errors::Error) -> String {
    error.to_string()
}

fn vm_ptr() -> Option<*mut jni::sys::JavaVM> {
    static VM: LazyLock<Option<Vm>> = LazyLock::new(discover_vm);
    VM.as_ref().map(|vm| vm.0)
}

fn discover_vm() -> Option<Vm> {
    // SAFETY: loading a system library and calling the JNI invocation API
    // exactly as its C declaration does.
    unsafe {
        let symbol = [c"libart.so", c"libnativehelper.so"]
            .iter()
            .find_map(|library| symbol(library.as_ptr()))?;
        let created: GetCreatedJavaVms = std::mem::transmute(symbol);
        let mut vm: *mut jni::sys::JavaVM = std::ptr::null_mut();
        let mut count: jni::sys::jsize = 0;
        (created(&mut vm, 1, &mut count) == 0 && count > 0 && !vm.is_null()).then_some(Vm(vm))
    }
}

/// # Safety
/// `library` is a NUL-terminated library name; the handle is kept open.
unsafe fn symbol(library: *const c_char) -> Option<*mut c_void> {
    let handle = unsafe { libc::dlopen(library, libc::RTLD_NOW) };
    if handle.is_null() {
        return None;
    }
    let symbol = unsafe { libc::dlsym(handle, c"JNI_GetCreatedJavaVMs".as_ptr()) };
    (!symbol.is_null()).then_some(symbol)
}
