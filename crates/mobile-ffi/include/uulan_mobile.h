// C functions exported by crates/mobile-ffi (UulanMobileFFI.xcframework on iOS and
// libuulan_mobile.so on Android). Viewer symbols match host/Sources/CUulan/include/uulan.h
// so UulanAppleCore can share the same Swift bindings across macOS and iOS.
// Strings are UTF-8; strings returned by these functions are freed with uulan_free_string.
#ifndef UULAN_MOBILE_H
#define UULAN_MOBILE_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct UulanNet UulanNet;

enum {
    UULAN_EV_CURSOR_SHAPE = 1,    // a=id b=hot_x c=hot_y d=w e=h, data = straight-alpha BGRA
    UULAN_EV_CURSOR_SET = 2,      // a=id
    UULAN_EV_CLIPBOARD = 3,       // data = UTF-8 text
    UULAN_EV_PRIVACY = 4,         // a=state (0=off, 1=on, 2=unsupported, 3=displays off, 4=off at the host),
                                  // data = UTF-8 text for the user (toast; may be empty)
    UULAN_EV_STREAM_SIZE = 5,     // a=w b=h c=first frame id; sent right before that frame
    UULAN_EV_CLOSED = 6,          // a=flags (bit0: retry_recommended, bit1: by_host_bye),
                                  // data = reason (UTF-8); once, never after uulan_net_close
    UULAN_EV_CLIPBOARD_FILES = 7, // a=clip id, data = JSON {id, label, files, total, tops: [[name, is_dir]]}
    UULAN_EV_NOTICE = 8,          // data = UTF-8 text for the user (toast)
    UULAN_EV_TRANSFER = 9,        // data = UTF-8 JSON array [{dir, title, detail, fraction, cancelling}]
    UULAN_EV_CHROMA = 10,         // a=mode (0=4:2:0, 1=4:4:4)
    UULAN_EV_SECOND_SCREEN = 11,  // this is the host's second screen: a=side (1 right, 2 left, 3 above,
                                  // 4 below its main display; 0: it has none), data = the words for it,
                                  // JSON {enter, hands_off, input_on}
};

typedef void (*uulan_frame_cb)(void *ctx, const uint8_t *data, size_t len, uint32_t id, bool key);
typedef void (*uulan_event_cb)(void *ctx, uint32_t kind, uint32_t a, uint32_t b, uint32_t c, uint32_t d,
                               uint32_t e, const uint8_t *data, size_t len);
typedef void (*uulan_release_cb)(void *ctx);

void uulan_free_string(char *s);
void uulan_free_bytes(uint8_t *p, size_t len);

// ---- Mobile initialization, discovery, config & metadata ----

/// Initializes mobile directory overrides (config/data dir, downloads dir) and cleans old staged files.
/// Call once at app startup before config or file operations. Null/empty strings leave defaults.
void uulan_mobile_init(const char *data_dir, const char *download_dir);

/// Discovers LAN hosts via UDP broadcast (control port + 2) and optional unicast probes to `saved_json`.
/// `port`: control port (0 defaults to 47800).
/// `saved_json`: optional JSON array [{"addr": "...", "port": 47800}, ...] (nullable).
/// `timeout_ms`: wait duration in milliseconds (0 defaults to 800 ms).
/// Returns JSON array [{addr, port, version, name, os, caps, via, mac_via, displays: [{id, width, height, main, name}]}]
/// (caps: CAP_* bits, 0 from a host older than them; second_screen: "yes", "no" (it lacks what it
/// takes) or "old" (a uulan from before second screens)).
/// Free with uulan_free_string.
char *uulan_mobile_discover(uint16_t port, const char *saved_json, uint32_t timeout_ms);

/// Loads config.json as UTF-8 JSON (same schema as desktop uulan_core::config::Config).
/// Free with uulan_free_string.
char *uulan_mobile_config_load(void);

/// Saves config.json from UTF-8 JSON (partial fields fall back to defaults via serde(default)).
bool uulan_mobile_config_save(const char *json);

/// Keys (uulan_core::keymap): a platform's key code -> PC Set-1 scancode (0xE0xx = extended),
/// 0 if none. A USB HID keyboard usage (iOS UIKeyboardHIDUsage):
uint16_t uulan_key_from_hid(uint16_t usage);
/// A macOS virtual key code:
uint16_t uulan_key_from_mac(uint16_t keycode);
/// A character typed on a soft keyboard (US layout); `shift` (may be NULL) says if it needs Shift:
uint16_t uulan_key_for_char(uint32_t ch, bool *shift);

/// 超级屏's sizes for a host with this OS as JSON [{index, label, width, height, scale}] (0 x 0: this
/// viewer's own screen; not every index is there). Free with uulan_free_string.
char *uulan_mobile_super_screens(uint8_t host_os);

/// Returns key combos for `host_os` (0=Mac, 1=Windows) as JSON array:
/// [{index, label, keys, scancodes: [u16...]}]. Free with uulan_free_string.
char *uulan_mobile_combos(uint8_t host_os);

/// Returns stream/settings options metadata exported from uulan-core as JSON:
/// {resolutions: [{id, label, width, height}], fps_choices: [u16...], qualities: [{id, label}],
///  codecs: [{id, label}], appearances: [{id, label}]}. Free with uulan_free_string.
char *uulan_mobile_stream_options(void);

/// 检查更新：`releases_json` 是 https://api.github.com/repos/jizizr/uulan/releases 的内容（自己取），
/// `channel` "android" / "ios"，`current` 是 app 的版本（"0.1.0" 或 "0.1.0-nightly (abc1234)"）。
/// {"update": {version, nightly, url, date, notes: [String]} | null}，或 {"error": "..."}。
/// Free with uulan_free_string.
char *uulan_mobile_update_check(const char *releases_json, const char *channel, const char *current);

/// Builds connection params JSON for uulan_net_connect from Settings JSON + target metadata.
/// Free with uulan_free_string.
char *uulan_mobile_build_params(const char *settings_json, const char *password, uint32_t display_id,
                                uint32_t native_w, uint32_t native_h, bool hevc_available);

// ---- 副屏: this device as the host's second screen ----

/// The params for it, as uulan_mobile_build_params. `host_os`: the host's (0 Mac or not known,
/// 1 Windows); screen_*: this screen's pixels the way it is held now, and its scale in percent. Being
/// one starts with input off (uulan_net_set_input). Free with uulan_free_string.
char *uulan_mobile_second_screen_params(const char *settings_json, const char *password, uint8_t host_os,
                                        uint32_t screen_w, uint32_t screen_h, uint32_t scale,
                                        const char *device_name, bool hevc_available);
/// What the choices are called: {control, screen, sides: [{code, label}],
/// text_sizes: [{id, label}]}. Free with uulan_free_string.
char *uulan_mobile_second_screen_labels(void);

// ---- Viewer network session (compatible with uulan.h) ----

/// Blocking connect. `params`: JSON {host, port, password, width, height, fps, kbps, hevc, audio,
/// clipboard, chroma_444, video_transport, display_id, cursor_in_video, swap_ctrl_cmd, viewport_w,
/// viewport_h, screen_w, screen_h, screen_scale, resume} (screen_*: this device's screen in pixels
/// and its scale in percent; a host with no display of its own makes a virtual one that size.
/// resume: from uulan_net_leave), second_screen (be the host's second screen, under this device name;
/// screen_* is then the monitor asked for).
/// NULL on failure, reason in *err (free with uulan_free_string).
UulanNet *uulan_net_connect(const char *params, char **err);

/// HelloAck as JSON: {token, udp_port, width, height, fps, kbps, hevc, chroma_444, audio, clipboard,
/// file_clip, file_clip_bidir, file_browse, cursor_in_video, telemetry, display_id,
/// displays: [{id, width, height, main, name}], host_name, host_os, peer_ip, tcp_fd}.
char *uulan_net_info(const UulanNet *h);

/// Starts video; callbacks come from two threads until `release(ctx)`, which is called once.
/// `on_frame` runs on the receive thread: copy the frame, queue it and return.
void uulan_net_start(const UulanNet *h, void *ctx, uulan_frame_cb on_frame, uulan_event_cb on_event,
                     uulan_release_cb release);

/// Ends the session (no UULAN_EV_CLOSED follows). The handle stays valid until uulan_net_free.
void uulan_net_close(const UulanNet *h);
/// The same, to connect again right away: the host's privacy screen stays as it is meanwhile. Returns
/// `resume` for that connection's `params` (free with uulan_free_string).
char *uulan_net_leave(const UulanNet *h);
void uulan_net_free(UulanNet *h);

void uulan_net_key(const UulanNet *h, uint16_t scancode, bool down);
bool uulan_net_is_paste(const UulanNet *h, uint16_t scancode);
void uulan_net_mouse_move(const UulanNet *h, uint16_t x, uint16_t y);
void uulan_net_mouse_relative(const UulanNet *h, int32_t dx, int32_t dy);
void uulan_net_mouse_button(const UulanNet *h, uint8_t button, bool down, uint16_t x, uint16_t y, bool here);
/// `flags`: the Scroll message's (1 = continuous: trackpad, touch; 2 = coasting on after the fingers).
void uulan_net_scroll(const UulanNet *h, int16_t dx, int16_t dy, uint8_t flags);
void uulan_net_release_all(const UulanNet *h);
void uulan_net_clipboard(const UulanNet *h, const char *text);
void uulan_net_clipboard_files(const UulanNet *h, const char *clip_json);
void uulan_net_withdraw_clipboard_files(const UulanNet *h);
void uulan_net_viewport(const UulanNet *h, uint32_t w, uint32_t hgt);
void uulan_net_visible(const UulanNet *h, bool visible);
void uulan_net_privacy(const UulanNet *h, bool on); // older apps: the black cover or off
/// mode 0 off, 1 black cover (隐私屏), 2 displays dark (熄屏); the answer is UULAN_EV_PRIVACY.
void uulan_net_privacy_mode(const UulanNet *h, uint8_t mode);
/// 超级屏: mode 2 with the size of the virtual monitor the host's windows gather on (pixels,
/// scale in percent; 0 x 0: this viewer's screen).
void uulan_net_super_screen(const UulanNet *h, uint16_t w, uint16_t hgt, uint16_t scale);
/// Picks 超级屏 size `index` of uulan_mobile_super_screens (picked again: off). Returns the note to
/// show (free with uulan_free_string).
char *uulan_net_super_screen_pick(const UulanNet *h, uint32_t index);
/// The index of the 超级屏 size that is on, or -1.
int32_t uulan_net_super_screen_current(const UulanNet *h);
/// 副屏: whether touches, the mouse and the keyboard here work the host. Off in a new session.
void uulan_net_set_input(const UulanNet *h, bool on);
/// 副屏: to that side of the host's main display (as in UULAN_EV_SECOND_SCREEN, which answers).
void uulan_net_move_second_screen(const UulanNet *h, uint8_t side);
/// 副屏: the person ended it; before uulan_net_close, so the host takes the display away at once
/// (a session that just breaks off keeps it a while, for coming back). Waits up to 0.2 s.
void uulan_net_end_second_screen(const UulanNet *h);
/// Syncs the viewer's saved privacy-screen picture to the host (live-updates if already shown).
void uulan_net_sync_privacy_image(const UulanNet *h);
/// Saves or clears (NULL/0) the viewer's privacy-screen picture; returns NULL on success or error
/// text (free with uulan_free_string).
char *uulan_set_privacy_image(const uint8_t *data, size_t len);
bool uulan_has_privacy_image(void);
void uulan_net_file_pull(const UulanNet *h);
void uulan_net_request_keyframe(const UulanNet *h, bool throttled);

void uulan_net_stats(const UulanNet *h, uint64_t *frames, uint64_t *bytes, uint64_t *rtt_us);
bool uulan_net_video_tcp(const UulanNet *h);
/// Percent of the packets that did not come the first time, between the last two uulan_net_stats.
double uulan_net_loss(const UulanNet *h);
bool uulan_net_audio_format(const UulanNet *h, uint32_t *rate, uint16_t *channels);
size_t uulan_net_audio_pop(const UulanNet *h, int16_t *out, size_t n, uint32_t prebuffer_ms);

// ---- Clipboard files & file transfer ----

char *uulan_clip_decode(const uint8_t *data, size_t len);
char *uulan_files_fetch(uint64_t viewer, uint32_t clip);
char *uulan_files_list_clip(uint64_t viewer, uint32_t clip);
bool uulan_files_cancel_send(uint64_t viewer);
bool uulan_files_cancel_recv(uint64_t viewer);
bool uulan_files_cancel_all(uint64_t viewer);
/// Returns JSON array [{dir: "send"|"recv", title, detail, fraction (float|null), cancelling}].
/// Free with uulan_free_string.
char *uulan_files_transfer_status(uint64_t viewer);

char *uulan_viewer_offer_files(uint64_t viewer, const char *paths_json);
char *uulan_viewer_offer_image(uint64_t viewer, const uint8_t *png, size_t len);
void uulan_viewer_clear_files(uint64_t viewer);
bool uulan_viewer_file_connect(uint64_t viewer, const char *host, uint16_t port, uint32_t token, char **err);
void uulan_viewer_file_close(uint64_t viewer);
/// Binds `viewer` file transfer/notice events to `h`'s event callback (UULAN_EV_TRANSFER / UULAN_EV_NOTICE).
void uulan_viewer_bind_net(uint64_t viewer, const UulanNet *h);

char *uulan_files_list_dir(uint64_t viewer, const char *path, bool hidden);
bool uulan_files_download(uint64_t viewer, const char *paths_json);
bool uulan_files_send(uint64_t viewer, const char *paths_json);

#ifdef __cplusplus
}
#endif

#endif
