//! Copy-paste of files both ways between the host's side of a file connection (FileLink + Shelf,
//! as uulan-host-core serves it and mac/host.rs reaches it) and the viewer's C interface
//! (uulan_mobile), over a real file connection on localhost.

use serde_json::Value;
use std::ffi::{c_char, CStr, CString};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Arc;
use uulan_core::files::{DestFn, EventFn, FileLink, Shelf};
use uulan_core::net::read_msg;
use uulan_core::proto::{CLIP_FILES, FILE_HELLO};
use uulan_mobile::*;

fn take_c_str(p: *mut c_char) -> String {
    assert!(!p.is_null());
    let s = unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned();
    unsafe { uulan_free_string(p) };
    s
}

#[test]
fn bidir_mac_ffi_clip_round_trip() {
    let base = std::env::temp_dir().join(format!("uulan-mac-ffi-test-{}", std::process::id()));
    let src = base.join("src");
    let sub = src.join("中文目录/空目录");
    std::fs::create_dir_all(&sub).unwrap();
    let file_a = src.join("测试.txt");
    let file_b = src.join("中文目录/data.bin");
    let file_empty = src.join("zero.bin");
    let bytes_a = b"hello bidirectional mac ffi".to_vec();
    let bytes_b: Vec<u8> = (0..65536).map(|i| (i & 0xff) as u8).collect();
    std::fs::write(&file_a, &bytes_a).unwrap();
    std::fs::write(&file_b, &bytes_b).unwrap();
    std::fs::write(&file_empty, b"").unwrap();

    let token: u32 = 0x55AA_1234;
    let viewer_id: u64 = 77_001;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();

    let shelf = Arc::new(Shelf::default());
    let stage = base.join("host-stage");
    let host_shelf = shelf.clone();
    let accept_t = std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let (ty, body) = read_msg(&mut s).unwrap();
        assert_eq!(ty, FILE_HELLO);
        assert_eq!(FileLink::hello_token(&body), Some(token));
        let dest: DestFn = Arc::new(move |_| stage.clone());
        let ev: EventFn = Arc::new(|_| {});
        let link = FileLink::accept(s, dest, ev).unwrap();
        link.set_shelf(host_shelf);
        link
    });

    let host_c = CString::new("127.0.0.1").unwrap();
    let mut err_ptr: *mut c_char = std::ptr::null_mut();
    let connected = unsafe { uulan_viewer_file_connect(viewer_id, host_c.as_ptr(), port, token, &mut err_ptr) };
    assert!(connected, "connect failed: {}", if err_ptr.is_null() { String::new() } else { take_c_str(err_ptr) });
    let host_link = accept_t.join().unwrap();

    let paths_json = serde_json::json!([
        file_a.to_string_lossy(),
        file_empty.to_string_lossy(),
        src.join("中文目录").to_string_lossy()
    ])
    .to_string();
    let paths_c = CString::new(paths_json).unwrap();

    // 1. C -> H: Viewer offers -> Host decodes, lists, fetches.
    let v_clip_str = take_c_str(unsafe { uulan_viewer_offer_files(viewer_id, paths_c.as_ptr()) });
    let v_clip_val: Value = serde_json::from_str(&v_clip_str).unwrap();
    let v_clip_id = v_clip_val["id"].as_u64().unwrap() as u32;
    assert_eq!(v_clip_val["tops"].as_array().unwrap().len(), 3);

    // Verify ClipFiles wire encode + uulan_clip_decode round-trip.
    let wire = clip_from_json(&v_clip_val).unwrap().encode();
    assert_eq!(wire[0], CLIP_FILES);
    let decoded_str = take_c_str(unsafe { uulan_clip_decode(wire[1..].as_ptr(), wire.len() - 1) });
    let decoded_val: Value = serde_json::from_str(&decoded_str).unwrap();
    assert_eq!(decoded_val["id"].as_u64().unwrap() as u32, v_clip_id);

    let h_list_str = uulan_mobile::list_clip_json(Some(host_link.clone()), v_clip_id);
    let h_list: Value = serde_json::from_str(&h_list_str).unwrap();
    let h_rels: Vec<&str> = h_list["entries"].as_array().unwrap().iter().filter_map(|e| e["rel"].as_str()).collect();
    assert!(h_rels.contains(&"测试.txt"));
    assert!(h_rels.contains(&"zero.bin"));
    assert!(h_rels.contains(&"中文目录/data.bin"));
    assert!(h_rels.contains(&"中文目录/空目录"));

    let h_fetch_str = uulan_mobile::fetch_clip_json(Some(host_link.clone()), v_clip_id, "the viewer");
    let h_fetch: Value = serde_json::from_str(&h_fetch_str).unwrap();
    let fetched_paths: Vec<&str> = h_fetch["paths"].as_array().unwrap().iter().filter_map(|p| p.as_str()).collect();
    assert_eq!(fetched_paths.len(), 3);
    assert_eq!(std::fs::read(fetched_paths[0]).unwrap(), bytes_a);
    assert_eq!(std::fs::read(fetched_paths[1]).unwrap(), Vec::<u8>::new());
    assert_eq!(std::fs::read(PathBuf::from(fetched_paths[2]).join("data.bin")).unwrap(), bytes_b);
    assert!(PathBuf::from(fetched_paths[2]).join("空目录").is_dir());

    // 2. H -> C: Host offers -> uulan_clip_decode -> Viewer lists, fetches.
    let h_paths: Vec<PathBuf> = serde_json::from_str(paths_c.to_str().unwrap()).unwrap();
    let h_wire = shelf.offer(h_paths).encode();
    assert_eq!(h_wire[0], CLIP_FILES);
    let h_decoded_str = take_c_str(unsafe { uulan_clip_decode(h_wire[1..].as_ptr(), h_wire.len() - 1) });
    let h_decoded: Value = serde_json::from_str(&h_decoded_str).unwrap();
    let h_clip_id = h_decoded["id"].as_u64().unwrap() as u32;

    let v_list_str = take_c_str(unsafe { uulan_files_list_clip(viewer_id, h_clip_id) });
    let v_list: Value = serde_json::from_str(&v_list_str).unwrap();
    assert_eq!(v_list["entries"].as_array().unwrap().len(), 5);

    let v_fetch_str = take_c_str(unsafe { uulan_files_fetch(viewer_id, h_clip_id) });
    let v_fetch: Value = serde_json::from_str(&v_fetch_str).unwrap();
    let v_paths: Vec<&str> = v_fetch["paths"].as_array().unwrap().iter().filter_map(|p| p.as_str()).collect();
    assert_eq!(v_paths.len(), 3);
    assert_eq!(std::fs::read(v_paths[0]).unwrap(), bytes_a);
    assert_eq!(std::fs::read(v_paths[1]).unwrap(), Vec::<u8>::new());
    assert_eq!(std::fs::read(PathBuf::from(v_paths[2]).join("data.bin")).unwrap(), bytes_b);

    // 3. Clear & session end withdrawal.
    unsafe { uulan_viewer_clear_files(viewer_id) };
    shelf.clear();
    let after_clear_h = uulan_mobile::list_clip_json(Some(host_link.clone()), v_clip_id);
    assert!(serde_json::from_str::<Value>(&after_clear_h).unwrap()["error"].is_string());
    let after_clear_v = take_c_str(unsafe { uulan_files_list_clip(viewer_id, h_clip_id) });
    assert!(serde_json::from_str::<Value>(&after_clear_v).unwrap()["error"].is_string());

    unsafe { uulan_viewer_file_close(viewer_id) };
    host_link.close();
    let _ = std::fs::remove_dir_all(&base);
}
