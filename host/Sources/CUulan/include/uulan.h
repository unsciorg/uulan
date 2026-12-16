// C functions the Rust app (client/, which links UulanMac) exports for the Swift code.
// Implemented in crates/mobile-ffi (shared with the phone apps): the viewer's connection
// (uulan_core::net, shared with the Windows viewer), and in client/src/mac/mod.rs: the host's
// copied files. Strings are UTF-8; strings returned here are freed with uulan_free_string.
#ifndef UULAN_H
#define UULAN_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

typedef struct UulanNet UulanNet;

enum {
    UULAN_EV_CURSOR_SHAPE = 1,  // a=id b=hot_x c=hot_y d=w e=h, data = straight-alpha BGRA
    UULAN_EV_CURSOR_SET = 2,    // a=id
    UULAN_EV_CLIPBOARD = 3,     // data = UTF-8 text
    UULAN_EV_PRIVACY = 4,       // a=state (P.privacy*), data = UTF-8 text for the user (may be empty)
    UULAN_EV_STREAM_SIZE = 5,   // a=w b=h c=first frame id; sent right before that frame
    UULAN_EV_CLOSED = 6,        // a=flags (bit0: retry_recommended, bit1: by_host_bye),
                                // data = reason (UTF-8); once, never after uulan_net_close
    UULAN_EV_CLIPBOARD_FILES = 7, // a=clip id, data = JSON {id, label, files, total, tops: [[name, is_dir]]}
    UULAN_EV_NOTICE = 8,        // data = UTF-8 text for the user (shown as a toast)
    UULAN_EV_TRANSFER = 9,      // data = UTF-8 JSON array [{dir, title, detail, fraction, cancelling}]
    UULAN_EV_CHROMA = 10,       // a=mode (0=4:2:0, 1=4:4:4)
};

typedef void (*uulan_frame_cb)(void *ctx, const uint8_t *data, size_t len, uint32_t id, bool key);
typedef void (*uulan_event_cb)(void *ctx, uint32_t kind, uint32_t a, uint32_t b, uint32_t c, uint32_t d,
                               uint32_t e, const uint8_t *data, size_t len);
typedef void (*uulan_release_cb)(void *ctx);

void uulan_free_string(char *s);

/// Blocking connect. `params`: JSON {host, port, password, width, height, fps, kbps, hevc, audio,
/// clipboard, chroma_444, video_transport, display_id, cursor_in_video, viewport_w, viewport_h, screen_w, screen_h,
/// screen_scale}. NULL on failure, reason in *err.
UulanNet *uulan_net_connect(const char *params, char **err);
/// HelloAck as JSON (see uulan_net_info in crates/mobile-ffi/src/lib.rs).
char *uulan_net_info(const UulanNet *h);
/// Starts video; callbacks come from two threads until `release(ctx)`, which is called once.
/// `on_frame` runs on the receive thread: copy the frame, queue it and return.
void uulan_net_start(const UulanNet *h, void *ctx, uulan_frame_cb on_frame, uulan_event_cb on_event,
                     uulan_release_cb release);
/// Ends the session (no UULAN_EV_CLOSED follows). The handle stays valid until uulan_net_free.
void uulan_net_close(const UulanNet *h);
void uulan_net_free(UulanNet *h);

void uulan_net_key(const UulanNet *h, uint16_t scancode, bool down);
/// Would this key down (a scancode as sent, after any Ctrl/Cmd swap) paste on the host, given the
/// keys held now? (Ctrl+V on Windows, Cmd+V on a Mac.)
bool uulan_net_is_paste(const UulanNet *h, uint16_t scancode);
void uulan_net_mouse_move(const UulanNet *h, uint16_t x, uint16_t y);
void uulan_net_mouse_relative(const UulanNet *h, int32_t dx, int32_t dy);
void uulan_net_mouse_button(const UulanNet *h, uint8_t button, bool down, uint16_t x, uint16_t y, bool here);
void uulan_net_scroll(const UulanNet *h, int16_t dx, int16_t dy);
void uulan_net_release_all(const UulanNet *h);
void uulan_net_clipboard(const UulanNet *h, const char *text);
/// Announces copied files on the viewer's clipboard to the host (JSON {id, label, files, total,
/// tops: [[name, is_dir]]}; empty tops withdraws).
void uulan_net_clipboard_files(const UulanNet *h, const char *clip_json);
/// Withdraws any files previously announced by the viewer to the host.
void uulan_net_withdraw_clipboard_files(const UulanNet *h);
void uulan_net_viewport(const UulanNet *h, uint32_t w, uint32_t hgt);
void uulan_net_visible(const UulanNet *h, bool visible);
void uulan_net_privacy(const UulanNet *h, bool on);
/// mode 0 off, 1 black cover (隐私屏), 2 displays dark (熄屏); the answer is UULAN_EV_PRIVACY
/// (a = state, data = what to tell the user).
void uulan_net_privacy_mode(const UulanNet *h, uint8_t mode);
/// 超级屏: mode 2 with the size of the virtual monitor a Windows host shows meanwhile (pixels,
/// scale in percent) instead of this viewer's screen.
void uulan_net_super_screen(const UulanNet *h, uint16_t w, uint16_t hgt, uint16_t scale);
/// Picks 超级屏 size `index` of the shared list (again: off); the note to show (free with
/// uulan_free_string).
char *uulan_net_super_screen_pick(const UulanNet *h, uint32_t index);
/// The index of the 超级屏 size that is on, or -1.
int32_t uulan_net_super_screen_current(const UulanNet *h);
/// Syncs the viewer's saved privacy-screen picture to the host (live-updates if already shown).
void uulan_net_sync_privacy_image(const UulanNet *h);
/// Saves or clears (NULL/0) the viewer's privacy-screen picture; returns NULL on success or error
/// text (free with uulan_free_string).
char *uulan_set_privacy_image(const uint8_t *data, size_t len);
bool uulan_has_privacy_image(void);
void uulan_net_file_pull(const UulanNet *h);
void uulan_net_request_keyframe(const UulanNet *h, bool throttled);

/// Decodes a T_CLIPBOARD format-1 payload (bytes after format byte 1) into clip JSON
/// {id, label, files, total, tops: [[name, is_dir]]}, or NULL if invalid. Free with uulan_free_string.
char *uulan_clip_decode(const uint8_t *data, size_t len);

/// Blocking, off the main thread: has the host send the files it copied (`clip`, from
/// UULAN_EV_CLIPBOARD_FILES) to a staged folder here, over viewer `viewer`'s file connection.
/// JSON {"paths": [...]} (the copied items, in order) or {"error": "..."}.
char *uulan_files_fetch(uint64_t viewer, uint32_t clip);
/// Blocking, off the main thread: lists the files in `clip` over viewer `viewer`'s file connection.
/// JSON {"entries": [{rel, dir, size, modified_ms}]} or {"error": "..."}.
char *uulan_files_list_clip(uint64_t viewer, uint32_t clip);
/// Cancels an incoming file batch on viewer `viewer`'s file connection.
bool uulan_files_cancel_recv(uint64_t viewer);

/// Viewer, off the main thread: registers local copied files on viewer `viewer`'s ClipShelf and
/// returns clip JSON {id, label, files, total, tops} (or NULL on empty/error). Free with uulan_free_string.
char *uulan_viewer_offer_files(uint64_t viewer, const char *paths_json);
/// A picture copied here (PNG bytes): clip JSON with "image": true, or NULL when too big.
char *uulan_viewer_offer_image(uint64_t viewer, const uint8_t *png, size_t len);
/// Clears viewer `viewer`'s ClipShelf.
void uulan_viewer_clear_files(uint64_t viewer);
/// Opens (or replaces) viewer `viewer`'s file connection directly (for standalone sessions / selftest).
bool uulan_viewer_file_connect(uint64_t viewer, const char *host, uint16_t port, uint32_t token, char **err);
/// Closes viewer `viewer`'s file connection and clears its ClipShelf.
void uulan_viewer_file_close(uint64_t viewer);

/// Blocking, off the main thread: what is in the host's folder `path` ("" the top level: places,
/// drives / volumes). JSON {"dir", "parent" (null at the top level), "entries": [{name, path,
/// kind ("file" / "folder" / "drive" / "place"), size, modified_ms}]} or {"error": "..."}.
char *uulan_files_list_dir(uint64_t viewer, const char *path, bool hidden);
/// Has the host send `paths_json` (a JSON array of paths from uulan_files_list_dir) into this
/// Mac's Downloads; false if the file connection is gone. Errors come later, as toasts.
bool uulan_files_download(uint64_t viewer, const char *paths_json);

void uulan_free_bytes(uint8_t *p, size_t len);

/// Keys (crates/core/src/keymap.rs): a key on this Mac's keyboard (its virtual key code) -> PC
/// Set-1 scancode (0xE0xx = extended), 0 if none.
uint16_t uulan_key_from_mac(uint16_t keycode);

// ---- clipboard policy (Rust, client/src/mac/clip.rs; crates/core/src/clip_watch.rs): what a
// copy here announces, and 微信输入法's pictures put back. One handle per ClipboardSync.

/// `files`: files and pictures copied here are announced.
uint64_t uulan_clip_new(bool files);
void uulan_clip_free(uint64_t h);
/// Files or a picture copied here were announced last.
bool uulan_clip_announced(uint64_t h);
void uulan_clip_reset(uint64_t h);
/// The pasteboard changed here. `kind`: 0 something else, 1 files (`data` a JSON array of paths),
/// 2 a picture (PNG), 3 text (UTF-8). Returns 0 nothing, 1 send the text, 2 announce the files,
/// 3 announce the picture, 4 put the picture back, 5 withdraw what was announced; with 1-4 `out`
/// gets the text / JSON paths / PNG (free with uulan_free_bytes).
uint8_t uulan_clip_changed(uint64_t h, uint8_t kind, const uint8_t *data, size_t len, uint8_t **out, size_t *out_len);
/// What the other side copied was put on the pasteboard here: 1 files, 2 the picture (`png`), 3 text.
void uulan_clip_remote(uint64_t h, uint8_t kind, const uint8_t *png, size_t len);

// ---- host: the engine (Rust, client/src/mac/host.rs) behind the Swift adapters
// (UulanMac/HostAdapters.swift). `id` is the session's, from ls_hs_open. Any thread.

/// The engine's clock in microseconds: Swift converts its timestamps to it.
uint64_t uulan_hs_now_us(void);
/// While ls_hs_video_start runs, once the display's size is known: out[6] = base w, h, stream w,
/// h, fps, kbps. False if the session is gone.
bool uulan_hs_plan(uint64_t id, uint32_t native_w, uint32_t native_h, uint32_t *out);
/// One encoded access unit (timestamps in uulan_hs_now_us time, 0 unknown).
void uulan_hs_frame(uint64_t id, const uint8_t *data, size_t len, bool key, uint64_t capture_us,
                    uint64_t encode_done_us, uint32_t frame_id);
/// Interleaved s16 PCM, `samples` values in all.
void uulan_hs_audio(uint64_t id, const int16_t *pcm, size_t samples, uint8_t channels, uint32_t rate,
                    uint64_t capture_us);
/// How long the video waiting to be sent takes at the pacing rate.
uint64_t uulan_hs_backlog_us(uint64_t id);

// HEVC region updates (UulanMac/RegionEncoder.swift): the engine decides what each capture
// becomes; Swift keeps the captures and the VideoToolbox encoders.

/// An NV12 picture's planes (a locked CVPixelBuffer).
typedef struct {
    uint8_t *y;
    size_t y_stride;
    uint8_t *uv;
    size_t uv_stride;
} UulanNv12;
/// What the capture `cur` (w×h) becomes, against `prev` (the capture sent last; NULL none);
/// `busy`: full-size pictures are still being encoded. 0: nothing to send; 1: a packet went out as
/// frame `frame_id`; 2: encode, out[10] = atlas w, h (0: the whole capture with the full-size
/// encoder), kbps, IDR, up to two atlas sizes to close first (w, h; 0 none), the atlas picture's
/// QP (0: the encoder's rate control at kbps), then whether to call uulan_hs_region_estimate once
/// the picture is with the encoder; 3: finish the pictures in flight first, then ask again; 4: the
/// pictures' planes are needed (y may be NULL until then): lock them, then ask again.
uint8_t uulan_hs_region_plan(uint64_t id, const UulanNv12 *prev, const UulanNv12 *cur, uint16_t w, uint16_t h,
                             bool force_key, uint32_t kbps, uint64_t capture_us, uint32_t frame_id, bool busy,
                             uint32_t *out);
/// Blocks the viewer got blurred (atlas pictures at a high QP, masked pictures) that have stopped
/// changing, sent again sharp from `cur` (the capture sent last): returns and does as
/// uulan_hs_region_plan (its packet or picture carries no capture: now is its capture time).
uint8_t uulan_hs_region_refine(uint64_t id, const UulanNv12 *cur, uint16_t w, uint16_t h, uint32_t kbps,
                               uint32_t frame_id, bool busy, uint32_t *out);
/// When to call uulan_hs_region_refine next: µs from now; 0: nothing is blurred.
uint64_t uulan_hs_region_refine_due(uint64_t id);
/// A plain picture handed to the encoder (out[9] of the plan): `cur` compared with `prev` (the
/// capture before it), for what region updates would have sent instead.
void uulan_hs_region_estimate(uint64_t id, const UulanNv12 *prev, const UulanNv12 *cur, uint16_t w, uint16_t h);
/// Copies the changed blocks of `cur` into `atlas` (the planned atlas size).
bool uulan_hs_region_pack(uint64_t id, const UulanNv12 *cur, uint16_t w, uint16_t h, const UulanNv12 *atlas);
/// The atlas encoder couldn't be opened or packed: encode the whole capture with the full-size
/// encoder instead; out[2] = IDR, kbps.
bool uulan_hs_region_unavailable(uint64_t id, uint32_t *out);
/// The oldest picture being encoded failed (its encoder starts over with an IDR).
void uulan_hs_region_failed(uint64_t id);
/// The oldest picture being encoded, its access unit: true if it went out as frame `frame_id`.
bool uulan_hs_region_finish(uint64_t id, const uint8_t *au, size_t len, bool key, uint64_t capture_us,
                            uint64_t encode_done_us, uint32_t frame_id);

/// In ls_hs_video_resize, before the new encoder takes a frame: its first frame id and whether it
/// is 4:4:4 (the viewer hears the new size first).
void uulan_hs_announce(uint64_t id, uint32_t first_id, bool chroma_444);
/// A message to the viewer on the control connection (pointer shapes).
void uulan_hs_send(uint64_t id, uint8_t type, const uint8_t *data, size_t len);
/// A keyframe for the viewer (throttled).
void uulan_hs_keyframe(uint64_t id);
/// Ends the session: `why` for the log, `for_viewer` shown there; `retry`: offer to reconnect.
void uulan_hs_fail(uint64_t id, const char *why, const char *for_viewer, bool retry);
/// Copied on this Mac: text; files (JSON array of paths, [] = withdraw); a picture (PNG); or
/// "the files copied before are no longer copied".
void uulan_hs_copied_text(uint64_t id, const char *text);
void uulan_hs_copied_files(uint64_t id, const char *paths_json);
void uulan_hs_copied_image(uint64_t id, const uint8_t *png, size_t len);
void uulan_hs_copied_clear(uint64_t id);
/// ⌃⌥P typed at this Mac while the privacy screen is up.
void uulan_hs_privacy_hotkey(uint64_t id);

/// Self-test: the host on `port` (NULL, or the error: free with uulan_free_string), off, the
/// current viewer disconnected, whether a session is up; files the viewer copies kept for
/// uulan_hs_test_take_clips (JSON [{"token", "clip"}]) instead of going on the pasteboard; files
/// "copied" on this Mac during the session.
char *uulan_hs_test_start(uint16_t port, const char *password, const char *telemetry_log);
void uulan_hs_test_stop(void);
void uulan_hs_test_disconnect(void);
bool uulan_hs_test_has_session(void);
void uulan_hs_test_watch_clips(bool on);
char *uulan_hs_test_take_clips(void);
void uulan_hs_test_copy_files(const char *paths_json);

/// Host, off the main thread: lists the files in viewer's `clip` over host's file connection.
/// JSON {"entries": [{rel, dir, size, modified_ms}]} or {"error": "..."}.
char *uulan_host_files_list(uint32_t token, uint32_t clip);
/// Host, off the main thread: fetches viewer's `clip` into a staged folder over host's file connection.
/// JSON {"paths": [...]} or {"error": "..."}.
char *uulan_host_files_fetch(uint32_t token, uint32_t clip);
/// Host: cancels an incoming file batch on host's file connection.
bool uulan_host_files_cancel_recv(uint32_t token);
/// Host: sends a notice text to the viewer over the file connection.
void uulan_host_notice(uint32_t token, const char *text);

void uulan_net_stats(const UulanNet *h, uint64_t *frames, uint64_t *bytes, uint64_t *rtt_us);
bool uulan_net_video_tcp(const UulanNet *h);
bool uulan_net_audio_format(const UulanNet *h, uint32_t *rate, uint16_t *channels);
/// Audio render thread: fills `n` interleaved samples, returns how many were real.
size_t uulan_net_audio_pop(const UulanNet *h, int16_t *out, size_t n, uint32_t prebuffer_ms);

#endif
