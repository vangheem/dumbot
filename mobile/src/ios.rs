//! The iOS host's side of the app: a C interface the Swift shell (`ios/Host.swift`) drives.
//! UIKit owns the scene, the view and its `CAMetalLayer`, the display link and the keyboard;
//! Rune draws into the layer through `rune::embed::LayerHost` and gets touches, text, insets
//! and dark mode from the shell. (Rune's own iOS window, through winit, predates scenes, which
//! iOS 27 requires, and has no soft keyboard.)
#![allow(unsafe_code)]

use std::cell::RefCell;
use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use rune::embed::LayerHost;
use rune::{Ime, Key, KeyEvent, Mods, TouchPhase};

use crate::App;

struct Host {
    layer: LayerHost<App>,
    dirty: Arc<AtomicBool>,
    animating: bool,
    next: Option<Instant>,
    /// What the app asked the shell to do: copy text, open a URL.
    copy: Option<String>,
    urls: Vec<String>,
}

thread_local! {
    static HOST: RefCell<Option<Host>> = const { RefCell::new(None) };
}

fn with<T>(f: impl FnOnce(&mut Host) -> T) -> Option<T> {
    HOST.with(|h| h.borrow_mut().as_mut().map(f))
}

/// Starts the app on `layer` (a `CAMetalLayer`), `width` × `height` points at `scale`.
///
/// # Safety
/// `layer` must be a `CAMetalLayer` that outlives the app; call on the main thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dumbot_ios_start(
    layer: *mut c_void,
    width: f32,
    height: f32,
    scale: f32,
    dark: bool,
) -> bool {
    crate::use_app_storage();
    rune::embed::prewarm();
    let dirty = Arc::new(AtomicBool::new(true));
    let d = dirty.clone();
    let wake: rune::Waker = Arc::new(move || d.store(true, Ordering::Release));
    let spec = crate::spec();
    let state = (spec.init)();
    // SAFETY: the shell passes its view's layer, which lives as long as the app.
    match unsafe {
        LayerHost::from_core_animation_layer(
            layer,
            &spec,
            state,
            (width, height),
            scale,
            dark,
            wake,
        )
    } {
        Ok(layer) => {
            HOST.with(|h| {
                *h.borrow_mut() = Some(Host {
                    layer,
                    dirty,
                    animating: true,
                    next: None,
                    copy: None,
                    urls: Vec::new(),
                })
            });
            true
        }
        Err(e) => {
            eprintln!("dumbot: couldn't start: {e}");
            false
        }
    }
}

/// One display-link tick: draws a frame if anything changed or is moving. Returns 1 when a
/// text field has focus (the shell shows the keyboard), 0 otherwise.
#[unsafe(no_mangle)]
pub extern "C" fn dumbot_ios_tick() -> i32 {
    with(|h| {
        let now = Instant::now();
        let due = h.dirty.swap(false, Ordering::AcqRel)
            || h.animating
            || h.next.is_some_and(|t| t <= now);
        if due {
            let f = h.layer.frame();
            h.animating = f.animating;
            h.next = f
                .wake_after_secs
                .map(|s| now + Duration::from_secs_f64(s.max(0.0)));
            let rt = h.layer.runtime_mut();
            if let Some(w) = rt.copy_request.take() {
                h.copy = Some(w.content().text().to_string());
            }
            h.urls.extend(rt.take_url_requests());
        }
        i32::from(h.layer.runtime().ime_area.is_some())
    })
    .unwrap_or(0)
}

#[unsafe(no_mangle)]
pub extern "C" fn dumbot_ios_resize(width: f32, height: f32, scale: f32) {
    with(|h| {
        h.layer.resize((width, height), scale);
        h.dirty.store(true, Ordering::Release);
    });
}

/// Safe-area insets (top, right, bottom, left) and the keyboard's overlap, in points.
#[unsafe(no_mangle)]
pub extern "C" fn dumbot_ios_insets(top: f32, right: f32, bottom: f32, left: f32, keyboard: f32) {
    with(|h| {
        let rt = h.layer.runtime_mut();
        rt.set_safe_area([top, right, bottom, left]);
        rt.set_keyboard_inset(keyboard);
        h.dirty.store(true, Ordering::Release);
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn dumbot_ios_dark(dark: bool) {
    with(|h| {
        h.layer.runtime_mut().set_system_dark(dark);
        h.dirty.store(true, Ordering::Release);
    });
}

/// A touch: `phase` 0 began, 1 moved, 2 ended, 3 cancelled; `time` in seconds.
#[unsafe(no_mangle)]
pub extern "C" fn dumbot_ios_touch(id: u64, phase: i32, x: f32, y: f32, time: f64) {
    let phase = match phase {
        0 => TouchPhase::Started,
        1 => TouchPhase::Moved,
        2 => TouchPhase::Ended,
        _ => TouchPhase::Cancelled,
    };
    with(|h| {
        h.layer.runtime_mut().touch(id, phase, x, y, time);
        h.dirty.store(true, Ordering::Release);
    });
}

/// Text the keyboard typed.
///
/// # Safety
/// `text` is a NUL-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dumbot_ios_insert_text(text: *const c_char) {
    // SAFETY: the caller passes a C string.
    let text = unsafe { CStr::from_ptr(text) }
        .to_string_lossy()
        .into_owned();
    with(|h| {
        let rt = h.layer.runtime_mut();
        if text == "\n" {
            rt.key(KeyEvent {
                key: Key::Enter,
                mods: Mods::default(),
            });
        } else {
            rt.ime(Ime::Commit(text));
        }
        h.dirty.store(true, Ordering::Release);
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn dumbot_ios_delete_backward() {
    with(|h| {
        h.layer.runtime_mut().key(KeyEvent {
            key: Key::Backspace,
            mods: Mods::default(),
        });
        h.dirty.store(true, Ordering::Release);
    });
}

/// Text to put on the pasteboard (`kind` 0) or a URL to open (`kind` 1), if the app asked
/// for one; free it with `dumbot_ios_free`.
#[unsafe(no_mangle)]
pub extern "C" fn dumbot_ios_take(kind: i32) -> *mut c_char {
    let s = with(|h| {
        if kind == 0 {
            h.copy.take()
        } else if h.urls.is_empty() {
            None
        } else {
            Some(h.urls.remove(0))
        }
    })
    .flatten();
    s.and_then(|s| CString::new(s).ok())
        .map_or(std::ptr::null_mut(), CString::into_raw)
}

/// # Safety
/// `s` came from `dumbot_ios_take`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dumbot_ios_free(s: *mut c_char) {
    if !s.is_null() {
        // SAFETY: made by `CString::into_raw` in `dumbot_ios_take`.
        drop(unsafe { CString::from_raw(s) });
    }
}
