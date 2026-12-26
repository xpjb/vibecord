use crate::VibecordApp;
use chad::{Config, RedrawMode, wgpu};
use jni::errors::ThrowRuntimeExAndDefault;
use jni::objects::{Global, JByteArray, JClass, JObject, JString, JValue};
use jni::{EnvUnowned, JavaVM};
use std::sync::{Mutex, OnceLock};

chad::android_entry!(
    VibecordApp,
    Config {
        redraw: RedrawMode::OnDemand,
        device_limits: wgpu::Limits {
            max_texture_dimension_2d: 4096,
            ..wgpu::Limits::downlevel_defaults()
        },
        ..Default::default()
    },
    VibecordApp::init_android
);

struct ActivityBridge {
    vm: JavaVM,
    activity: Global<JObject<'static>>,
}

type FilePickCallback = Box<dyn FnOnce(Result<(String, String, Vec<u8>), String>) + Send>;

static ACTIVITY: OnceLock<Mutex<Option<ActivityBridge>>> = OnceLock::new();
static FILE_PICK_CB: OnceLock<Mutex<Option<FilePickCallback>>> = OnceLock::new();

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_pburke_vibecord_VibecordActivity_nativeAttachActivity<'local>(
    mut unowned_env: EnvUnowned<'local>,
    _class: JClass<'local>,
    activity: JObject<'local>,
) {
    unowned_env
        .with_env(|env| -> Result<(), jni::errors::Error> {
            let vm = env.get_java_vm()?;
            let global = env.new_global_ref(activity)?;
            *ACTIVITY
                .get_or_init(|| Mutex::new(None))
                .lock()
                .unwrap() = Some(ActivityBridge {
                vm,
                activity: global,
            });
            Ok(())
        })
        .resolve::<ThrowRuntimeExAndDefault>();
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_pburke_vibecord_VibecordActivity_nativeDetachActivity<'local>(
    _unowned_env: EnvUnowned<'local>,
    _class: JClass<'local>,
) {
    if let Some(slot) = ACTIVITY.get() {
        *slot.lock().unwrap() = None;
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_pburke_vibecord_VibecordActivity_nativeOnFilePicked<'local>(
    mut unowned_env: EnvUnowned<'local>,
    _class: JClass<'local>,
    filename: JString<'local>,
    mime: JString<'local>,
    bytes: JByteArray<'local>,
    error: JString<'local>,
) {
    let result: Option<Result<(String, String, Vec<u8>), String>> = unowned_env
        .with_env(
            |env| -> Result<Option<Result<(String, String, Vec<u8>), String>>, jni::errors::Error> {
                if !error.is_null() {
                    let msg = error.try_to_string(env)?;
                    return Ok(Some(Err(msg)));
                }
                if bytes.is_null() {
                    return Ok(Some(Err("No file data received".into())));
                }
                let name = if filename.is_null() {
                    "upload.bin".to_owned()
                } else {
                    filename.try_to_string(env)?
                };
                let mime_str = if mime.is_null() {
                    "application/octet-stream".to_owned()
                } else {
                    mime.try_to_string(env)?
                };
                let raw = env.convert_byte_array(&bytes)?;
                Ok(Some(Ok((name, mime_str, raw))))
            },
        )
        .resolve::<ThrowRuntimeExAndDefault>();
    let result = result.unwrap_or_else(|| Err("Failed to read file via JNI".into()));

    if let Some(cb) = FILE_PICK_CB
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap()
        .take()
    {
        cb(result);
    }
}

pub fn copy_to_clipboard(text: &str) {
    let Some(slot) = ACTIVITY.get() else {
        return;
    };
    let guard = slot.lock().unwrap();
    let Some(bridge) = guard.as_ref() else {
        return;
    };
    let _ = bridge.vm.attach_current_thread(|env| -> jni::errors::Result<()> {
        let jtext = env.new_string(text)?;
        env.call_method(
            &bridge.activity,
            jni::jni_str!("copyText"),
            jni::jni_sig!("(Ljava/lang/String;)V"),
            &[JValue::Object(jtext.as_ref())],
        )?;
        Ok(())
    });
}

pub fn read_from_clipboard() -> Option<String> {
    let slot = ACTIVITY.get()?;
    let guard = slot.lock().unwrap();
    let bridge = guard.as_ref()?;
    bridge
        .vm
        .attach_current_thread(|env| -> jni::errors::Result<Option<String>> {
            let obj = env
                .call_method(
                    &bridge.activity,
                    jni::jni_str!("readText"),
                    jni::jni_sig!("()Ljava/lang/String;"),
                    &[],
                )?
                .l()?;
            if obj.is_null() {
                return Ok(None);
            }
            let s = env.cast_local::<JString>(obj)?.try_to_string(env)?;
            Ok((!s.is_empty()).then_some(s))
        })
        .ok()
        .flatten()
}

pub fn pick_file(
    mime_filter: &str,
    on_done: impl FnOnce(Result<(String, String, Vec<u8>), String>) + Send + 'static,
) -> bool {
    let Some(slot) = ACTIVITY.get() else {
        return false;
    };
    let guard = slot.lock().unwrap();
    let Some(bridge) = guard.as_ref() else {
        return false;
    };
    *FILE_PICK_CB
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap() = Some(Box::new(on_done));
    bridge
        .vm
        .attach_current_thread(|env| -> jni::errors::Result<()> {
            let jmime = env.new_string(mime_filter)?;
            env.call_method(
                &bridge.activity,
                jni::jni_str!("pickFile"),
                jni::jni_sig!("(Ljava/lang/String;)V"),
                &[JValue::Object(jmime.as_ref())],
            )?;
            Ok(())
        })
        .is_ok()
}
