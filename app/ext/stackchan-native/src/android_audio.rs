//! Android `RECORD_AUDIO`: check it on PTT, and ask for it the first time.
//!
//! NSH sets `ndk-context` (the process's JavaVM and application `Context`)
//! when it makes the first `NshView`, so cpal's Oboe backend needs nothing
//! from us. `requestPermissions` still needs an `Activity`, which NSH keeps
//! only on its Java side: `NshView$Lifecycles.registered.views[0]` is a live
//! view whose `getContext()` is that activity. This runs as an NSH
//! main-thread task, where `FindClass` sees the app's class loader.

use jni::objects::{JObject, JValue};
use jni::{JNIEnv, JavaVM};

/// `android.permission.RECORD_AUDIO`.
const RECORD_AUDIO: &str = "android.permission.RECORD_AUDIO";
/// Request code of the microphone prompt (never reported to AppActivity).
const REQUEST_CODE: i32 = 0x5343;
/// `PackageManager.PERMISSION_GRANTED`.
const PERMISSION_GRANTED: i32 = 0;

/// Asks for `RECORD_AUDIO` when PTT starts without it. Idempotent: the
/// media watchdog retries capture on its own once the grant lands.
pub fn ensure_microphone() {
    queue(|| match microphone_granted() {
        Ok(true) => {}
        Ok(false) => {
            log::warn!("pcm: asking for RECORD_AUDIO");
            if let Err(error) = request_microphone() {
                log::warn!("pcm: microphone permission: {error}");
            }
        }
        Err(error) => log::warn!("pcm: microphone permission: {error}"),
    });
}

/// Whether the app holds `RECORD_AUDIO` right now.
pub fn granted() -> bool {
    microphone_granted().unwrap_or(false)
}

/// Runs `task` after the next commit, on the Android UI thread.
fn queue(task: impl FnOnce() + Send + 'static) {
    let answer = nsh_core::element::run_on_main_thread(task);
    nsh_core::element::spawn(async move {
        let _ = answer.await;
    });
}

fn microphone_granted() -> Result<bool, String> {
    let vm = java_vm()?;
    let mut env = vm.attach_current_thread().map_err(err)?;
    let context = ndk_context::android_context();
    // SAFETY: NSH keeps this global reference for the process's life.
    let context = unsafe { JObject::from_raw(context.context().cast()) };
    let permission = env.new_string(RECORD_AUDIO).map_err(err)?;
    let result = env
        .call_method(
            &context,
            "checkSelfPermission",
            "(Ljava/lang/String;)I",
            &[JValue::Object(&JObject::from(permission))],
        )
        .map_err(err)?
        .i()
        .map_err(err)?;
    Ok(result == PERMISSION_GRANTED)
}

/// `Activity.requestPermissions` on the UI thread.
fn request_microphone() -> Result<(), String> {
    let vm = java_vm()?;
    let mut env = vm.attach_current_thread().map_err(err)?;
    let activity = find_activity(&mut env)?;
    let permission = env.new_string(RECORD_AUDIO).map_err(err)?;
    let permissions = env
        .new_object_array(1, "java/lang/String", JObject::null())
        .map_err(err)?;
    env.set_object_array_element(&permissions, 0, JObject::from(permission))
        .map_err(err)?;
    env.call_method(
        &activity,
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

fn java_vm() -> Result<JavaVM, String> {
    let context = ndk_context::android_context();
    // SAFETY: `ndk-context` holds the process's live VM.
    unsafe { JavaVM::from_raw(context.vm().cast()) }.map_err(err)
}

fn err(error: impl std::fmt::Display) -> String {
    error.to_string()
}
