//! Android JNI bridge mapping `com.uulan.app.core.UulanNative` to `uulan-mobile-ffi`.
//!
//! Sessions are handed to Kotlin as handles into a registry, not as pointers (see `SESSIONS`).
//! Video frames are delivered non-blockingly on `udp-rx` and events on `viewer-events`.
//! Both threads attach to the JVM once via `attach_current_thread_permanently()` (auto-detached
//! on thread exit by `jni-rs`), wrap every callback in a local frame to prevent local-ref
//! table leaks, and invoke `onClosed()` + release the `GlobalRef` when both threads finish.
//! The callback's method ids are looked up once per session, and a frame goes to Kotlin as a
//! direct ByteBuffer over our own memory (valid during `onFrame` only), so the receive thread
//! allocates nothing on the Java heap per frame.

use jni::objects::{GlobalRef, JByteArray, JClass, JIntArray, JLongArray, JMethodID, JObject, JShortArray, JString, JValue};
use jni::signature::{Primitive, ReturnType};
use jni::sys::{jboolean, jint, jlong, jvalue, JNI_VERSION_1_6};
use jni::{JNIEnv, JavaVM};
use std::ffi::c_void;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use crate::{
    clip_decode_impl, files_cancel_all_impl, files_cancel_recv_impl, files_cancel_send_impl, files_download_impl,
    files_fetch_impl, files_list_clip_impl, files_list_dir_impl, files_send_impl, files_transfer_status_impl,
    mobile_build_params_impl, mobile_config_load_impl, mobile_config_save_impl, mobile_discover_impl,
    mobile_init_impl, net_clipboard_files_impl, net_close_impl, net_connect_impl, net_info_impl, net_start_impl,
    net_stats_impl, viewer_bind_net_impl, viewer_file_close_impl, viewer_file_connect_impl, viewer_offer_files_impl, viewer_offer_image_impl,
    NetSession,
};
use uulan_core::files::ClipFiles;
use uulan_core::proto::ScrollKind;
use uulan_core::session_ui;

static JAVA_VM: OnceLock<JavaVM> = OnceLock::new();

/// Sessions handed to Kotlin, by handle (never 0). Kotlin calls in from several threads (UI
/// input, stats, the audio and decoder threads) and frees a session when it ends; a call made
/// with a handle that is already gone does nothing, and one still running keeps its session
/// alive (it holds an `Arc`) until it returns. A raw pointer as the handle crashed instead.
static SESSIONS: Mutex<Vec<(jlong, Arc<NetSession>)>> = Mutex::new(Vec::new());
static NEXT_HANDLE: AtomicI64 = AtomicI64::new(1);

fn register(s: Box<NetSession>) -> jlong {
    let handle = NEXT_HANDLE.fetch_add(1, Ordering::Relaxed);
    SESSIONS.lock().unwrap().push((handle, Arc::from(s)));
    handle
}

fn session(handle: jlong) -> Option<Arc<NetSession>> {
    SESSIONS.lock().unwrap().iter().find(|(h, _)| *h == handle).map(|(_, s)| s.clone())
}

fn unregister(handle: jlong) -> Option<Arc<NetSession>> {
    let mut v = SESSIONS.lock().unwrap();
    let i = v.iter().position(|(h, _)| *h == handle)?;
    Some(v.remove(i).1)
}

#[no_mangle]
pub extern "system" fn JNI_OnLoad(vm: JavaVM, _reserved: *mut c_void) -> jint {
    let _ = JAVA_VM.set(vm);
    JNI_VERSION_1_6
}

struct JniCallbackCtx {
    vm: JavaVM,
    callback: GlobalRef,
    on_frame: JMethodID,
    on_event: JMethodID,
    on_closed: JMethodID,
}

impl JniCallbackCtx {
    /// Looks the UulanCallback methods up once (the GlobalRef keeps their class loaded).
    fn new(env: &mut JNIEnv, vm: JavaVM, callback: &JObject) -> jni::errors::Result<Self> {
        let class = env.get_object_class(callback)?;
        let on_frame = env.get_method_id(&class, "onFrame", "(Ljava/nio/ByteBuffer;IZ)V")?;
        let on_event = env.get_method_id(&class, "onEvent", "(IIIIII[B)V")?;
        let on_closed = env.get_method_id(&class, "onClosed", "()V")?;
        Ok(Self { vm, callback: env.new_global_ref(callback)?, on_frame, on_event, on_closed })
    }

    /// Calls a void method of the callback; a Kotlin exception is cleared (logged by the JVM).
    fn call_void(&self, env: &mut JNIEnv, method: JMethodID, args: &[jvalue]) {
        let _ = unsafe { env.call_method_unchecked(&self.callback, method, ReturnType::Primitive(Primitive::Void), args) };
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_clear();
        }
    }

    fn with_attached_env<F>(&self, f: F)
    where
        F: FnOnce(&mut JNIEnv),
    {
        let mut env = match self.vm.get_env() {
            Ok(env) => env,
            Err(_) => match self.vm.attach_current_thread_permanently() {
                Ok(env) => env,
                Err(_) => return,
            },
        };
        f(&mut env);
    }
}

impl Drop for JniCallbackCtx {
    fn drop(&mut self) {
        let call_closed = |env: &mut JNIEnv| {
            let _ = env.with_local_frame(8, |env| -> jni::errors::Result<()> {
                self.call_void(env, self.on_closed, &[]);
                Ok(())
            });
        };
        if let Ok(mut env) = self.vm.get_env() {
            call_closed(&mut env);
        } else if let Ok(mut guard) = self.vm.attach_current_thread() {
            call_closed(&mut guard);
        }
        // `self.callback` (GlobalRef) drops next and calls DeleteGlobalRef cleanly.
    }
}

fn jstr_to_string(env: &mut JNIEnv, s: &JString) -> String {
    if s.is_null() {
        return String::new();
    }
    env.get_string(s).map(Into::into).unwrap_or_default()
}

fn new_jstring<'a>(env: &mut JNIEnv<'a>, s: &str) -> jni::sys::jstring {
    env.new_string(s).map(|j| j.into_raw()).unwrap_or(std::ptr::null_mut())
}

fn throw_runtime(env: &mut JNIEnv, msg: &str) {
    let _ = env.throw_new("java/lang/RuntimeException", msg);
}

#[no_mangle]
pub extern "system" fn Java_com_uulan_app_core_UulanNative_init(
    mut env: JNIEnv,
    _class: JClass,
    data_dir: JString,
    download_dir: JString,
) {
    let d = jstr_to_string(&mut env, &data_dir);
    let dl = jstr_to_string(&mut env, &download_dir);
    mobile_init_impl(&d, &dl);
}

#[no_mangle]
pub extern "system" fn Java_com_uulan_app_core_UulanNative_discover<'a>(
    mut env: JNIEnv<'a>,
    _class: JClass,
    port: jint,
    saved_json: JString<'a>,
    timeout_ms: jint,
) -> jni::sys::jstring {
    let saved = jstr_to_string(&mut env, &saved_json);
    let out = mobile_discover_impl(port.max(0) as u16, &saved, timeout_ms.max(0) as u32);
    new_jstring(&mut env, &out)
}

#[no_mangle]
pub extern "system" fn Java_com_uulan_app_core_UulanNative_configLoad<'a>(
    mut env: JNIEnv<'a>,
    _class: JClass,
) -> jni::sys::jstring {
    new_jstring(&mut env, &mobile_config_load_impl())
}

#[no_mangle]
pub extern "system" fn Java_com_uulan_app_core_UulanNative_configSave(
    mut env: JNIEnv,
    _class: JClass,
    json: JString,
) -> jboolean {
    let s = jstr_to_string(&mut env, &json);
    mobile_config_save_impl(&s) as jboolean
}

/// An Android KEYCODE_* -> PC Set-1 scancode, 0 if none (uulan_core::keymap).
#[no_mangle]
pub extern "system" fn Java_com_uulan_app_core_UulanNative_keyFromAndroid(_env: JNIEnv, _class: JClass, key_code: jint) -> jint {
    uulan_core::keymap::from_android(key_code).map_or(0, jint::from)
}

/// A character typed on a soft keyboard -> its scancode, with 0x10000 set when it needs Shift;
/// 0 if none.
#[no_mangle]
pub extern "system" fn Java_com_uulan_app_core_UulanNative_keyForChar(_env: JNIEnv, _class: JClass, ch: jint) -> jint {
    match char::from_u32(ch as u32).and_then(uulan_core::keymap::for_char) {
        Some((sc, shift)) => jint::from(sc) | if shift { 0x10000 } else { 0 },
        None => 0,
    }
}

#[no_mangle]
pub extern "system" fn Java_com_uulan_app_core_UulanNative_combos<'a>(
    mut env: JNIEnv<'a>,
    _class: JClass,
    host_os: jint,
) -> jni::sys::jstring {
    let out = session_ui::combos_json(host_os.max(0) as u8).to_string();
    new_jstring(&mut env, &out)
}

#[no_mangle]
pub extern "system" fn Java_com_uulan_app_core_UulanNative_updateCheck<'a>(
    mut env: JNIEnv<'a>,
    _class: JClass,
    releases_json: JString,
    channel: JString,
    current: JString,
) -> jni::sys::jstring {
    let releases_json = jstr_to_string(&mut env, &releases_json);
    let channel = jstr_to_string(&mut env, &channel);
    let current = jstr_to_string(&mut env, &current);
    let out = crate::update_check_impl(&releases_json, &channel, &current);
    new_jstring(&mut env, &out)
}

#[no_mangle]
pub extern "system" fn Java_com_uulan_app_core_UulanNative_streamOptions<'a>(
    mut env: JNIEnv<'a>,
    _class: JClass,
) -> jni::sys::jstring {
    let out = session_ui::stream_options_json().to_string();
    new_jstring(&mut env, &out)
}

#[no_mangle]
pub extern "system" fn Java_com_uulan_app_core_UulanNative_buildParams<'a>(
    mut env: JNIEnv<'a>,
    _class: JClass,
    settings_json: JString<'a>,
    password: JString<'a>,
    display_id: jint,
    native_w: jint,
    native_h: jint,
    hevc_available: jboolean,
) -> jni::sys::jstring {
    let sj = jstr_to_string(&mut env, &settings_json);
    let pw = jstr_to_string(&mut env, &password);
    let out = mobile_build_params_impl(
        &sj,
        &pw,
        display_id as u32,
        native_w.max(0) as u32,
        native_h.max(0) as u32,
        hevc_available != 0,
    );
    new_jstring(&mut env, &out)
}

#[no_mangle]
pub extern "system" fn Java_com_uulan_app_core_UulanNative_netConnect(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jlong {
    let params = jstr_to_string(&mut env, &params_json);
    match net_connect_impl(&params) {
        Ok(session) => register(session),
        Err(msg) => {
            throw_runtime(&mut env, &msg);
            0
        }
    }
}

#[no_mangle]
pub unsafe extern "system" fn Java_com_uulan_app_core_UulanNative_netInfo<'a>(
    mut env: JNIEnv<'a>,
    _class: JClass,
    handle: jlong,
) -> jni::sys::jstring {
    let keep = session(handle);
    let ptr = keep.as_ref().map_or(std::ptr::null(), Arc::as_ptr);
    if ptr.is_null() {
        return new_jstring(&mut env, "{}");
    }
    new_jstring(&mut env, &net_info_impl(&*ptr))
}

#[no_mangle]
pub unsafe extern "system" fn Java_com_uulan_app_core_UulanNative_netStart(
    env: JNIEnv,
    _class: JClass,
    handle: jlong,
    callback: JObject,
) {
    let keep = session(handle);
    let ptr = keep.as_ref().map_or(std::ptr::null(), Arc::as_ptr);
    if ptr.is_null() || callback.is_null() {
        return;
    }
    let Ok(vm) = env.get_java_vm() else { return };
    let _ = JAVA_VM.get_or_init(|| match env.get_java_vm() {
        Ok(v) => v,
        Err(_) => unreachable!(),
    });
    let mut env = env;
    let ctx = match JniCallbackCtx::new(&mut env, vm, &callback) {
        Ok(ctx) => Arc::new(ctx),
        Err(e) => {
            if env.exception_check().unwrap_or(false) {
                let _ = env.exception_clear();
            }
            throw_runtime(&mut env, &format!("UulanCallback: {e}"));
            return;
        }
    };
    let ctx_f = ctx.clone();
    let ctx_e = ctx;

    net_start_impl(
        &*ptr,
        move |data, id, key| {
            if data.is_empty() {
                return;
            }
            ctx_f.with_attached_env(|env| {
                let _ = env.with_local_frame(4, |env| -> jni::errors::Result<()> {
                    // Kotlin copies it out before returning; the slice outlives the call.
                    let buf = unsafe { env.new_direct_byte_buffer(data.as_ptr() as *mut u8, data.len())? };
                    let args = [JValue::Object(&buf).as_jni(), JValue::Int(id as i32).as_jni(), JValue::Bool(key as u8).as_jni()];
                    ctx_f.call_void(env, ctx_f.on_frame, &args);
                    Ok(())
                });
            });
        },
        move |kind, a, b, c, d, e, data| {
            ctx_e.with_attached_env(|env| {
                let _ = env.with_local_frame(8, |env| -> jni::errors::Result<()> {
                    let arr_obj: JObject = if data.is_empty() {
                        JObject::null()
                    } else {
                        env.byte_array_from_slice(data)?.into()
                    };
                    let args = [
                        JValue::Int(kind as i32).as_jni(),
                        JValue::Int(a as i32).as_jni(),
                        JValue::Int(b as i32).as_jni(),
                        JValue::Int(c as i32).as_jni(),
                        JValue::Int(d as i32).as_jni(),
                        JValue::Int(e as i32).as_jni(),
                        JValue::Object(&arr_obj).as_jni(),
                    ];
                    ctx_e.call_void(env, ctx_e.on_event, &args);
                    Ok(())
                });
            });
        },
    );
}

#[no_mangle]
pub unsafe extern "system" fn Java_com_uulan_app_core_UulanNative_netClose(_env: JNIEnv, _class: JClass, handle: jlong) {
    let keep = session(handle);
    let ptr = keep.as_ref().map_or(std::ptr::null(), Arc::as_ptr);
    if !ptr.is_null() {
        net_close_impl(&*ptr);
    }
}

#[no_mangle]
pub extern "system" fn Java_com_uulan_app_core_UulanNative_netLeave<'a>(mut env: JNIEnv<'a>, _class: JClass, handle: jlong) -> jni::sys::jstring {
    let resume = session(handle).map_or(String::new(), |s| crate::net_leave_impl(&s));
    new_jstring(&mut env, &resume)
}

#[no_mangle]
pub unsafe extern "system" fn Java_com_uulan_app_core_UulanNative_netFree(_env: JNIEnv, _class: JClass, handle: jlong) {
    // The session goes once no call into it is still running (each holds an Arc).
    drop(unregister(handle));
}

#[no_mangle]
pub unsafe extern "system" fn Java_com_uulan_app_core_UulanNative_netKey(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
    scancode: jint,
    down: jboolean,
) {
    let keep = session(handle);
    let ptr = keep.as_ref().map_or(std::ptr::null(), Arc::as_ptr);
    if !ptr.is_null() {
        (*ptr).input.key(scancode as u16, down != 0);
    }
}

#[no_mangle]
pub unsafe extern "system" fn Java_com_uulan_app_core_UulanNative_netIsPaste(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
    scancode: jint,
) -> jboolean {
    let keep = session(handle);
    let ptr = keep.as_ref().map_or(std::ptr::null(), Arc::as_ptr);
    (!ptr.is_null() && (*ptr).input.is_paste(scancode as u16, (*ptr).info.host_os)) as jboolean
}

#[no_mangle]
pub unsafe extern "system" fn Java_com_uulan_app_core_UulanNative_netMouseMove(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
    x: jint,
    y: jint,
) {
    let keep = session(handle);
    let ptr = keep.as_ref().map_or(std::ptr::null(), Arc::as_ptr);
    if !ptr.is_null() {
        (*ptr).input.mouse_move(x as u16, y as u16);
    }
}

#[no_mangle]
pub unsafe extern "system" fn Java_com_uulan_app_core_UulanNative_netMouseRelative(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
    dx: jint,
    dy: jint,
) {
    let keep = session(handle);
    let ptr = keep.as_ref().map_or(std::ptr::null(), Arc::as_ptr);
    if !ptr.is_null() {
        (*ptr).input.mouse_relative(dx, dy);
    }
}

#[no_mangle]
pub unsafe extern "system" fn Java_com_uulan_app_core_UulanNative_netMouseButton(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
    button: jint,
    down: jboolean,
    x: jint,
    y: jint,
    here: jboolean,
) {
    let keep = session(handle);
    let ptr = keep.as_ref().map_or(std::ptr::null(), Arc::as_ptr);
    if ptr.is_null() {
        return;
    }
    let i = &(*ptr).input;
    if here != 0 {
        i.mouse_button_here(button as u8, down != 0);
    } else {
        i.mouse_button(button as u8, down != 0, x as u16, y as u16);
    }
}

#[no_mangle]
pub unsafe extern "system" fn Java_com_uulan_app_core_UulanNative_netScroll(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
    dx: jint,
    dy: jint,
    precise: jboolean,
) {
    let keep = session(handle);
    let ptr = keep.as_ref().map_or(std::ptr::null(), Arc::as_ptr);
    if !ptr.is_null() {
        let kind = if precise != 0 { ScrollKind::Fingers } else { ScrollKind::Wheel };
        (*ptr).input.scroll(dx as i16, dy as i16, kind);
    }
}

#[no_mangle]
pub unsafe extern "system" fn Java_com_uulan_app_core_UulanNative_netReleaseAll(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
) {
    let keep = session(handle);
    let ptr = keep.as_ref().map_or(std::ptr::null(), Arc::as_ptr);
    if !ptr.is_null() {
        (*ptr).input.release_all();
    }
}

#[no_mangle]
pub unsafe extern "system" fn Java_com_uulan_app_core_UulanNative_netClipboard(
    mut env: JNIEnv,
    _class: JClass,
    handle: jlong,
    text: JString,
) {
    let keep = session(handle);
    let ptr = keep.as_ref().map_or(std::ptr::null(), Arc::as_ptr);
    if !ptr.is_null() {
        let s = jstr_to_string(&mut env, &text);
        (*ptr).input.clipboard(&s);
    }
}

#[no_mangle]
pub unsafe extern "system" fn Java_com_uulan_app_core_UulanNative_netClipboardFiles(
    mut env: JNIEnv,
    _class: JClass,
    handle: jlong,
    clip_json: JString,
) {
    let keep = session(handle);
    let ptr = keep.as_ref().map_or(std::ptr::null(), Arc::as_ptr);
    if !ptr.is_null() {
        let s = jstr_to_string(&mut env, &clip_json);
        net_clipboard_files_impl(&*ptr, &s);
    }
}

#[no_mangle]
pub unsafe extern "system" fn Java_com_uulan_app_core_UulanNative_netWithdrawClipboardFiles(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
) {
    let keep = session(handle);
    let ptr = keep.as_ref().map_or(std::ptr::null(), Arc::as_ptr);
    if !ptr.is_null() {
        (*ptr).input.clipboard_files(&ClipFiles::empty());
    }
}

#[no_mangle]
pub unsafe extern "system" fn Java_com_uulan_app_core_UulanNative_netViewport(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
    w: jint,
    h: jint,
) {
    let keep = session(handle);
    let ptr = keep.as_ref().map_or(std::ptr::null(), Arc::as_ptr);
    if !ptr.is_null() {
        (*ptr).input.viewport(w.max(0) as u32, h.max(0) as u32);
    }
}

#[no_mangle]
pub unsafe extern "system" fn Java_com_uulan_app_core_UulanNative_netVisible(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
    visible: jboolean,
) {
    let keep = session(handle);
    let ptr = keep.as_ref().map_or(std::ptr::null(), Arc::as_ptr);
    if !ptr.is_null() {
        (*ptr).input.set_visible(visible != 0);
    }
}

#[no_mangle]
pub unsafe extern "system" fn Java_com_uulan_app_core_UulanNative_netPrivacy(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
    on: jboolean,
) {
    let keep = session(handle);
    let ptr = keep.as_ref().map_or(std::ptr::null(), Arc::as_ptr);
    if !ptr.is_null() {
        crate::privacy_ask(&*ptr, (on != 0) as u8);
    }
}

#[no_mangle]
pub unsafe extern "system" fn Java_com_uulan_app_core_UulanNative_netPrivacyMode(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
    mode: jint,
) {
    let keep = session(handle);
    let ptr = keep.as_ref().map_or(std::ptr::null(), Arc::as_ptr);
    if !ptr.is_null() {
        crate::privacy_ask(&*ptr, mode.clamp(0, 2) as u8);
    }
}

// ---- second screen (副屏), as uulan_mobile.h has it ----

#[no_mangle]
pub extern "system" fn Java_com_uulan_app_core_UulanNative_secondScreenParams<'a>(
    mut env: JNIEnv<'a>,
    _class: JClass,
    settings_json: JString<'a>,
    password: JString<'a>,
    host_os: jint,
    screen_w: jint,
    screen_h: jint,
    scale: jint,
    device_name: JString<'a>,
    hevc_available: jboolean,
) -> jni::sys::jstring {
    let sj = jstr_to_string(&mut env, &settings_json);
    let pw = jstr_to_string(&mut env, &password);
    let name = jstr_to_string(&mut env, &device_name);
    let screen = (screen_w.max(1) as u32, screen_h.max(1) as u32, scale.max(1) as u32);
    let out = crate::second_screen_params_impl(&sj, &pw, host_os.max(0) as u8, screen, &name, hevc_available != 0);
    new_jstring(&mut env, &out)
}

#[no_mangle]
pub extern "system" fn Java_com_uulan_app_core_UulanNative_secondScreenLabels<'a>(mut env: JNIEnv<'a>, _class: JClass) -> jni::sys::jstring {
    new_jstring(&mut env, &crate::second_screen_labels_impl())
}

#[no_mangle]
pub extern "system" fn Java_com_uulan_app_core_UulanNative_netSetInput(_env: JNIEnv, _class: JClass, handle: jlong, on: jboolean) {
    if let Some(s) = session(handle) {
        s.input.set_input_on(on != 0);
    }
}

#[no_mangle]
pub extern "system" fn Java_com_uulan_app_core_UulanNative_netMoveSecondScreen(_env: JNIEnv, _class: JClass, handle: jlong, side: jint) {
    if let (Some(s), Some(side)) = (session(handle), uulan_core::second_screen::Side::from_code(side.clamp(0, 255) as u8)) {
        s.input.move_second_screen(side);
    }
}

#[no_mangle]
pub extern "system" fn Java_com_uulan_app_core_UulanNative_netEndSecondScreen(_env: JNIEnv, _class: JClass, handle: jlong) {
    if let Some(s) = session(handle) {
        s.input.end_second_screen();
    }
}

#[no_mangle]
pub extern "system" fn Java_com_uulan_app_core_UulanNative_superScreens<'a>(mut env: JNIEnv<'a>, _class: JClass, host_os: jint) -> jni::sys::jstring {
    new_jstring(&mut env, &crate::super_screens_json(host_os as u8))
}

/// Picks 超级屏 size `index` (again: off); returns the note to show.
#[no_mangle]
pub extern "system" fn Java_com_uulan_app_core_UulanNative_netSuperScreen<'a>(
    mut env: JNIEnv<'a>,
    _class: JClass,
    handle: jlong,
    index: jint,
) -> jni::sys::jstring {
    let note = session(handle).map_or("", |s| crate::super_screen_pick(&s, index.max(0) as usize));
    new_jstring(&mut env, note)
}

/// The index of the 超级屏 size that is on, or -1.
#[no_mangle]
pub extern "system" fn Java_com_uulan_app_core_UulanNative_netSuperScreenCurrent(_env: JNIEnv, _class: JClass, handle: jlong) -> jint {
    session(handle).map_or(-1, |s| crate::super_screen_current(&s))
}

#[no_mangle]
pub unsafe extern "system" fn Java_com_uulan_app_core_UulanNative_netSyncPrivacyImage(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
) {
    let keep = session(handle);
    let ptr = keep.as_ref().map_or(std::ptr::null(), Arc::as_ptr);
    if !ptr.is_null() {
        (*ptr).input.sync_privacy_image();
    }
}

#[no_mangle]
pub unsafe extern "system" fn Java_com_uulan_app_core_UulanNative_setPrivacyImage<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    data: jni::objects::JByteArray<'local>,
) -> jni::sys::jstring {
    let bytes = if data.is_null() {
        None
    } else {
        match env.convert_byte_array(data) {
            Ok(b) if !b.is_empty() => Some(b),
            Ok(_) => None,
            Err(e) => return new_jstring(&mut env, &format!("读取图片失败：{e}")),
        }
    };
    match uulan_core::config::set_privacy_image_bytes(bytes.as_deref()) {
        Ok(()) => std::ptr::null_mut(),
        Err(e) => new_jstring(&mut env, &e),
    }
}

#[no_mangle]
pub unsafe extern "system" fn Java_com_uulan_app_core_UulanNative_hasPrivacyImage(
    _env: JNIEnv,
    _class: JClass,
) -> jboolean {
    uulan_core::config::has_privacy_image() as jboolean
}

#[no_mangle]
pub unsafe extern "system" fn Java_com_uulan_app_core_UulanNative_netFilePull(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
) {
    let keep = session(handle);
    let ptr = keep.as_ref().map_or(std::ptr::null(), Arc::as_ptr);
    if !ptr.is_null() {
        (*ptr).input.file_pull();
    }
}

#[no_mangle]
pub unsafe extern "system" fn Java_com_uulan_app_core_UulanNative_netRequestKeyframe(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
    throttled: jboolean,
) {
    let keep = session(handle);
    let ptr = keep.as_ref().map_or(std::ptr::null(), Arc::as_ptr);
    if ptr.is_null() {
        return;
    }
    if throttled != 0 {
        (*ptr).input.request_keyframe_throttled();
    } else {
        (*ptr).input.request_keyframe();
    }
}

#[no_mangle]
pub unsafe extern "system" fn Java_com_uulan_app_core_UulanNative_netStats(
    env: JNIEnv,
    _class: JClass,
    handle: jlong,
    out_stats: JLongArray,
) -> jboolean {
    let keep = session(handle);
    let ptr = keep.as_ref().map_or(std::ptr::null(), Arc::as_ptr);
    if ptr.is_null() || out_stats.is_null() {
        return 0;
    }
    let Ok(len) = env.get_array_length(&out_stats) else { return 0 };
    if len < 3 {
        return 0;
    }
    let (frames, bytes, rtt_us) = net_stats_impl(&*ptr);
    let buf = [frames as i64, bytes as i64, rtt_us as i64];
    env.set_long_array_region(&out_stats, 0, &buf).is_ok() as jboolean
}

#[no_mangle]
pub unsafe extern "system" fn Java_com_uulan_app_core_UulanNative_netAudioFormat(
    env: JNIEnv,
    _class: JClass,
    handle: jlong,
    out_fmt: JIntArray,
) -> jboolean {
    let keep = session(handle);
    let ptr = keep.as_ref().map_or(std::ptr::null(), Arc::as_ptr);
    if ptr.is_null() || out_fmt.is_null() {
        return 0;
    }
    let Ok(len) = env.get_array_length(&out_fmt) else { return 0 };
    if len < 2 {
        return 0;
    }
    if let Some((rate, channels)) = (*ptr).audio.format() {
        let buf = [rate as i32, channels as i32];
        env.set_int_array_region(&out_fmt, 0, &buf).is_ok() as jboolean
    } else {
        0
    }
}

#[no_mangle]
pub unsafe extern "system" fn Java_com_uulan_app_core_UulanNative_netAudioPop(
    env: JNIEnv,
    _class: JClass,
    handle: jlong,
    out_pcm: JShortArray,
    n: jint,
    prebuffer_ms: jint,
) -> jint {
    let keep = session(handle);
    let ptr = keep.as_ref().map_or(std::ptr::null(), Arc::as_ptr);
    if ptr.is_null() || out_pcm.is_null() || n <= 0 {
        return 0;
    }
    let Ok(cap) = env.get_array_length(&out_pcm) else { return 0 };
    let count = (n as usize).min(cap.max(0) as usize);
    if count == 0 {
        return 0;
    }
    // The audio thread calls this every few ms: keep its scratch buffer.
    thread_local! {
        static PCM: std::cell::RefCell<Vec<i16>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    PCM.with_borrow_mut(|tmp| {
        tmp.resize(count, 0);
        let real = (*ptr).audio.pop(tmp, prebuffer_ms.max(0) as u32);
        if env.set_short_array_region(&out_pcm, 0, tmp).is_err() {
            return 0;
        }
        real as jint
    })
}

#[no_mangle]
pub extern "system" fn Java_com_uulan_app_core_UulanNative_clipDecode<'a>(
    mut env: JNIEnv<'a>,
    _class: JClass,
    data: JByteArray<'a>,
) -> jni::sys::jstring {
    if data.is_null() {
        return std::ptr::null_mut();
    }
    let Ok(bytes) = env.convert_byte_array(&data) else {
        return std::ptr::null_mut();
    };
    match clip_decode_impl(&bytes) {
        Some(s) => new_jstring(&mut env, &s),
        None => std::ptr::null_mut(),
    }
}

#[no_mangle]
pub extern "system" fn Java_com_uulan_app_core_UulanNative_viewerFileConnect<'a>(
    mut env: JNIEnv<'a>,
    _class: JClass,
    viewer: jlong,
    host: JString<'a>,
    port: jint,
    token: jint,
) -> jni::sys::jstring {
    let h = jstr_to_string(&mut env, &host);
    match viewer_file_connect_impl(viewer as u64, &h, port.max(0) as u16, token as u32) {
        Ok(()) => std::ptr::null_mut(),
        Err(err) => new_jstring(&mut env, &err),
    }
}

#[no_mangle]
pub extern "system" fn Java_com_uulan_app_core_UulanNative_viewerFileClose(
    _env: JNIEnv,
    _class: JClass,
    viewer: jlong,
) {
    viewer_file_close_impl(viewer as u64);
}

#[no_mangle]
pub unsafe extern "system" fn Java_com_uulan_app_core_UulanNative_viewerBindNet(
    _env: JNIEnv,
    _class: JClass,
    viewer: jlong,
    handle: jlong,
) {
    let keep = session(handle);
    let ptr = keep.as_ref().map_or(std::ptr::null(), Arc::as_ptr);
    if !ptr.is_null() {
        viewer_bind_net_impl(viewer as u64, &(*ptr).event_tx);
    }
}

#[no_mangle]
pub extern "system" fn Java_com_uulan_app_core_UulanNative_viewerOfferFiles<'a>(
    mut env: JNIEnv<'a>,
    _class: JClass,
    viewer: jlong,
    paths_json: JString<'a>,
) -> jni::sys::jstring {
    let s = jstr_to_string(&mut env, &paths_json);
    match viewer_offer_files_impl(viewer as u64, &s) {
        Some(out) => new_jstring(&mut env, &out),
        None => std::ptr::null_mut(),
    }
}

#[no_mangle]
pub extern "system" fn Java_com_uulan_app_core_UulanNative_viewerOfferImage<'a>(
    mut env: JNIEnv<'a>,
    _class: JClass,
    viewer: jlong,
    png: jni::objects::JByteArray<'a>,
) -> jni::sys::jstring {
    let Ok(bytes) = env.convert_byte_array(&png) else { return std::ptr::null_mut() };
    match viewer_offer_image_impl(viewer as u64, &bytes) {
        Some(out) => new_jstring(&mut env, &out),
        None => std::ptr::null_mut(),
    }
}

#[no_mangle]
pub extern "system" fn Java_com_uulan_app_core_UulanNative_viewerClearFiles(
    _env: JNIEnv,
    _class: JClass,
    viewer: jlong,
) {
    crate::clear_viewer_shelf(viewer as u64);
}

#[no_mangle]
pub extern "system" fn Java_com_uulan_app_core_UulanNative_filesListDir<'a>(
    mut env: JNIEnv<'a>,
    _class: JClass,
    viewer: jlong,
    path: JString<'a>,
    hidden: jboolean,
) -> jni::sys::jstring {
    let p = jstr_to_string(&mut env, &path);
    let out = files_list_dir_impl(viewer as u64, &p, hidden != 0);
    new_jstring(&mut env, &out)
}

#[no_mangle]
pub extern "system" fn Java_com_uulan_app_core_UulanNative_filesDownload(
    mut env: JNIEnv,
    _class: JClass,
    viewer: jlong,
    paths_json: JString,
) -> jboolean {
    let s = jstr_to_string(&mut env, &paths_json);
    files_download_impl(viewer as u64, &s) as jboolean
}

#[no_mangle]
pub extern "system" fn Java_com_uulan_app_core_UulanNative_filesSend(
    mut env: JNIEnv,
    _class: JClass,
    viewer: jlong,
    paths_json: JString,
) -> jboolean {
    let s = jstr_to_string(&mut env, &paths_json);
    files_send_impl(viewer as u64, &s) as jboolean
}

#[no_mangle]
pub extern "system" fn Java_com_uulan_app_core_UulanNative_filesFetch<'a>(
    mut env: JNIEnv<'a>,
    _class: JClass,
    viewer: jlong,
    clip: jint,
) -> jni::sys::jstring {
    let out = files_fetch_impl(viewer as u64, clip as u32);
    new_jstring(&mut env, &out)
}

#[no_mangle]
pub extern "system" fn Java_com_uulan_app_core_UulanNative_filesListClip<'a>(
    mut env: JNIEnv<'a>,
    _class: JClass,
    viewer: jlong,
    clip: jint,
) -> jni::sys::jstring {
    let out = files_list_clip_impl(viewer as u64, clip as u32);
    new_jstring(&mut env, &out)
}

#[no_mangle]
pub extern "system" fn Java_com_uulan_app_core_UulanNative_filesCancelSend(
    _env: JNIEnv,
    _class: JClass,
    viewer: jlong,
) -> jboolean {
    files_cancel_send_impl(viewer as u64) as jboolean
}

#[no_mangle]
pub extern "system" fn Java_com_uulan_app_core_UulanNative_filesCancelRecv(
    _env: JNIEnv,
    _class: JClass,
    viewer: jlong,
) -> jboolean {
    files_cancel_recv_impl(viewer as u64) as jboolean
}

#[no_mangle]
pub extern "system" fn Java_com_uulan_app_core_UulanNative_filesCancelAll(
    _env: JNIEnv,
    _class: JClass,
    viewer: jlong,
) -> jboolean {
    files_cancel_all_impl(viewer as u64) as jboolean
}

#[no_mangle]
pub extern "system" fn Java_com_uulan_app_core_UulanNative_filesTransferStatus<'a>(
    mut env: JNIEnv<'a>,
    _class: JClass,
    viewer: jlong,
) -> jni::sys::jstring {
    let out = files_transfer_status_impl(viewer as u64);
    new_jstring(&mut env, &out)
}
