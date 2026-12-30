//! The functions of libmpv we use. What they accept: <https://mpv.io/manual/master/>

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::PathBuf;
use std::ptr::null;
use std::sync::Arc;
use std::time::{Duration, Instant};

use image::RgbaImage;
use libloading::Library;

/// Enough for a clock and a progress bar: mpv tells the position at each picture.
const POSITION_EVERY: Duration = Duration::from_millis(200);

const FORMAT_STRING: c_int = 1;
const FORMAT_INT64: c_int = 4;
const FORMAT_MAP: c_int = 8;
const FORMAT_BYTES: c_int = 9;

#[repr(C)]
struct RawEvent {
    id: c_int,
    error: c_int,
    reply: u64,
    data: *mut c_void,
}

#[repr(C)]
struct RawProperty {
    name: *const c_char,
    format: c_int,
    data: *mut c_void,
}

#[repr(C)]
struct RawEnd {
    reason: c_int,
    error: c_int,
}

#[repr(C)]
struct RawNode {
    value: RawValue,
    format: c_int,
}

#[repr(C)]
union RawValue {
    number: i64,
    map: *const RawMap,
    bytes: *const RawBytes,
}

#[repr(C)]
struct RawMap {
    len: c_int,
    values: *const RawNode,
    names: *const *const c_char,
}

#[repr(C)]
struct RawBytes {
    data: *const u8,
    len: usize,
}

type Handle = *mut c_void;

struct Api {
    create: unsafe extern "C" fn() -> Handle,
    initialize: unsafe extern "C" fn(Handle) -> c_int,
    destroy: unsafe extern "C" fn(Handle),
    set_option: unsafe extern "C" fn(Handle, *const c_char, *const c_char) -> c_int,
    set_property: unsafe extern "C" fn(Handle, *const c_char, *const c_char) -> c_int,
    get_property: unsafe extern "C" fn(Handle, *const c_char) -> *mut c_char,
    observe: unsafe extern "C" fn(Handle, u64, *const c_char, c_int) -> c_int,
    command: unsafe extern "C" fn(Handle, *const *const c_char) -> c_int,
    ask: unsafe extern "C" fn(Handle, *const *const c_char, *mut RawNode) -> c_int,
    free_answer: unsafe extern "C" fn(*mut RawNode),
    wait: unsafe extern "C" fn(Handle, f64) -> *mut RawEvent,
    wake: unsafe extern "C" fn(Handle),
    free: unsafe extern "C" fn(*mut c_void),
    error: unsafe extern "C" fn(c_int) -> *const c_char,
    // Last: the functions above live in it.
    _library: Library,
}

impl Api {
    fn load() -> Result<Self, String> {
        let beside = std::env::current_exe()
            .ok()
            .and_then(|exe| Some(exe.parent()?.join("libmpv-2.dll")))
            .unwrap_or_else(|| PathBuf::from("libmpv-2.dll"));
        // SAFETY: the library is the one shipped beside the program. The types are those of
        // mpv/client.h, which only grows within version 2.
        unsafe {
            let library =
                Library::new(&beside).map_err(|e| format!("{}: {e}", beside.display()))?;
            macro_rules! function {
                ($name:literal) => {
                    *library.get($name).map_err(|e| e.to_string())?
                };
            }
            Ok(Self {
                create: function!(b"mpv_create"),
                initialize: function!(b"mpv_initialize"),
                destroy: function!(b"mpv_terminate_destroy"),
                set_option: function!(b"mpv_set_option_string"),
                set_property: function!(b"mpv_set_property_string"),
                get_property: function!(b"mpv_get_property_string"),
                observe: function!(b"mpv_observe_property"),
                command: function!(b"mpv_command"),
                ask: function!(b"mpv_command_ret"),
                free_answer: function!(b"mpv_free_node_contents"),
                wait: function!(b"mpv_wait_event"),
                wake: function!(b"mpv_wakeup"),
                free: function!(b"mpv_free"),
                error: function!(b"mpv_error_string"),
                _library: library,
            })
        }
    }
}

impl RawNode {
    /// SAFETY: filled by mpv, and not freed yet.
    unsafe fn picture(&self) -> Option<RgbaImage> {
        if self.format != FORMAT_MAP {
            return None;
        }
        let (mut width, mut height, mut stride, mut pixels) = (0, 0, 0, &[][..]);
        // SAFETY: each value is of the type that its format says.
        unsafe {
            let map = &*self.value.map;
            for n in 0..map.len as usize {
                let node = &*map.values.add(n);
                match (CStr::from_ptr(*map.names.add(n)).to_bytes(), node.format) {
                    (b"w", FORMAT_INT64) => width = node.value.number as usize,
                    (b"h", FORMAT_INT64) => height = node.value.number as usize,
                    (b"stride", FORMAT_INT64) => stride = node.value.number as usize,
                    (b"data", FORMAT_BYTES) => {
                        let bytes = &*node.value.bytes;
                        pixels = std::slice::from_raw_parts(bytes.data, bytes.len);
                    }
                    _ => {}
                }
            }
        }
        // A line may be longer than what it shows.
        let lines = pixels.chunks(stride.max(1)).take(height);
        let shown = lines.filter_map(|line| line.get(..width * 4));
        RgbaImage::from_raw(
            width as u32,
            height as u32,
            shown.flatten().copied().collect(),
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// The values are texts, JSON for lists. Absent when nothing is playing.
    Property(String, Option<String>),
    Loaded,
    /// A jump begins.
    Seeking,
    /// The picture moves again after a start or a jump.
    Restarted,
    /// The video arrived at its end by itself.
    Finished,
    Failed(String),
}

pub struct Mpv {
    api: Api,
    handle: Handle,
    closing: std::sync::atomic::AtomicBool,
}

// SAFETY: mpv/client.h says that every function can be called from any thread, except
// `mpv_wait_event`, which only the thread started in `open` calls.
unsafe impl Send for Mpv {}
unsafe impl Sync for Mpv {}

fn text(value: &str) -> Result<CString, String> {
    CString::new(value).map_err(|_| "a text for the player holds a zero".to_owned())
}

impl Mpv {
    /// Opens the player and tells `listener` what happens, on another thread, until `close`.
    pub fn open(
        options: &[(&str, &str)],
        observed: &[&str],
        listener: impl Fn(Event) + Send + 'static,
    ) -> Result<Arc<Self>, String> {
        let api = Api::load()?;
        // SAFETY: no argument.
        let handle = unsafe { (api.create)() };
        if handle.is_null() {
            return Err("the player does not start".to_owned());
        }
        let mpv = Arc::new(Self {
            api,
            handle,
            closing: false.into(),
        });
        for (name, value) in options {
            let (c_name, value) = (text(name)?, text(value)?);
            // SAFETY: a live handle and two C strings.
            mpv.check(unsafe { (mpv.api.set_option)(handle, c_name.as_ptr(), value.as_ptr()) })
                .map_err(|e| format!("{name}: {e}"))?;
        }
        // SAFETY: a live handle.
        mpv.check(unsafe { (mpv.api.initialize)(handle) })?;
        for name in observed {
            let name = text(name)?;
            // SAFETY: a live handle and a C string.
            mpv.check(unsafe { (mpv.api.observe)(handle, 0, name.as_ptr(), FORMAT_STRING) })?;
        }
        let events = Arc::clone(&mpv);
        std::thread::spawn(move || events.listen(&listener));
        Ok(mpv)
    }

    fn listen(&self, listener: &dyn Fn(Event)) {
        let mut position_told: Option<Instant> = None;
        while let Some(event) = self.wait() {
            if let Some(Event::Property(name, Some(_))) = &event
                && name == "time-pos"
            {
                if position_told.is_some_and(|told| told.elapsed() < POSITION_EVERY) {
                    continue;
                }
                position_told = Some(Instant::now());
            }
            if let Some(event) = event {
                // The position just after a jump is never one of those left out.
                if event == Event::Restarted {
                    position_told = None;
                }
                listener(event);
            }
        }
        // SAFETY: nobody uses the handle any more: `close` was called.
        unsafe { (self.api.destroy)(self.handle) };
    }

    /// `None` once closed, `Some(None)` for an event of no interest.
    fn wait(&self) -> Option<Option<Event>> {
        // SAFETY: only one thread waits. What an event points to lives until the next wait, and is
        // of the type that mpv/client.h gives for its number.
        unsafe {
            let raw = &*(self.api.wait)(self.handle, -1.0);
            if self.closing.load(std::sync::atomic::Ordering::Acquire) || raw.id == 1 {
                return None;
            }
            Some(match raw.id {
                7 => {
                    let end = &*raw.data.cast::<RawEnd>();
                    match end.reason {
                        0 => Some(Event::Finished),
                        4 => Some(Event::Failed(self.reason(end.error))),
                        _ => None,
                    }
                }
                8 => Some(Event::Loaded),
                20 => Some(Event::Seeking),
                21 => Some(Event::Restarted),
                22 => {
                    let property = &*raw.data.cast::<RawProperty>();
                    let name = CStr::from_ptr(property.name).to_string_lossy();
                    let value = (property.format == FORMAT_STRING).then(|| {
                        CStr::from_ptr(*property.data.cast::<*const c_char>())
                            .to_string_lossy()
                            .into_owned()
                    });
                    Some(Event::Property(name.into_owned(), value))
                }
                _ => None,
            })
        }
    }

    /// Stops everything. Nothing may be asked afterwards.
    pub fn close(&self) {
        self.closing
            .store(true, std::sync::atomic::Ordering::Release);
        // SAFETY: a live handle: only `listen` destroys it, once woken.
        unsafe { (self.api.wake)(self.handle) };
    }

    pub fn command(&self, words: &[&str]) -> Result<(), String> {
        let texts = words
            .iter()
            .map(|w| text(w))
            .collect::<Result<Vec<_>, _>>()?;
        let mut pointers: Vec<_> = texts.iter().map(|w| w.as_ptr()).collect();
        pointers.push(null());
        // SAFETY: a live handle and a list of C strings that ends with a null.
        self.check(unsafe { (self.api.command)(self.handle, pointers.as_ptr()) })
            .map_err(|e| format!("{}: {e}", words.first().unwrap_or(&"")))
    }

    pub fn set(&self, name: &str, value: &str) -> Result<(), String> {
        let (c_name, value) = (text(name)?, text(value)?);
        // SAFETY: a live handle and two C strings.
        self.check(unsafe { (self.api.set_property)(self.handle, c_name.as_ptr(), value.as_ptr()) })
            .map_err(|e| format!("{name}: {e}"))
    }

    pub fn get(&self, name: &str) -> Option<String> {
        let name = text(name).ok()?;
        // SAFETY: a live handle and a C string. The answer is ours to free, once copied.
        unsafe {
            let raw = (self.api.get_property)(self.handle, name.as_ptr());
            if raw.is_null() {
                return None;
            }
            let value = CStr::from_ptr(raw).to_string_lossy().into_owned();
            (self.api.free)(raw.cast());
            Some(value)
        }
    }

    /// What the video shows now, without the subtitles. The pixels are blue first.
    pub fn picture(&self) -> Option<RgbaImage> {
        let words = [c"screenshot-raw", c"video", c"bgra"].map(CStr::as_ptr);
        let words = [words[0], words[1], words[2], null()];
        let mut answer = RawNode {
            value: RawValue { number: 0 },
            format: 0,
        };
        // SAFETY: a live handle, a list of C strings that ends with a null, and room for the answer.
        // It is ours to free, once copied.
        unsafe {
            if (self.api.ask)(self.handle, words.as_ptr(), &mut answer) < 0 {
                return None;
            }
            let picture = answer.picture();
            (self.api.free_answer)(&mut answer);
            picture
        }
    }

    fn reason(&self, code: c_int) -> String {
        // SAFETY: a constant text of the library for each code.
        unsafe { CStr::from_ptr((self.api.error)(code)) }
            .to_string_lossy()
            .into_owned()
    }

    fn check(&self, code: c_int) -> Result<(), String> {
        if code < 0 {
            Err(self.reason(code))
        } else {
            Ok(())
        }
    }
}
