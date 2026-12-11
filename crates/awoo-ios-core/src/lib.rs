pub mod engine;
pub mod text;

use std::ffi::{c_char, CStr, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::ptr;

use engine::{gunzip_file, IosAsrEngine};
use text::ReplacementEngine;

/// Opaque engine handle passed across the C ABI.
pub struct AwooEngine {
    inner: IosAsrEngine,
}

#[repr(C)]
pub struct AwooPushResult {
    pub partial_text: *mut c_char,
    pub speech_prob: f32,
    pub silence_ms: f32,
    pub heard_speech: bool,
    pub eou_triggered: bool,
}

#[repr(C)]
pub struct AwooFinishResult {
    pub text: *mut c_char,
    pub detected_lang: *mut c_char,
}

impl Default for AwooPushResult {
    fn default() -> Self {
        Self {
            partial_text: ptr::null_mut(),
            speech_prob: 0.0,
            silence_ms: 0.0,
            heard_speech: false,
            eou_triggered: false,
        }
    }
}

impl Default for AwooFinishResult {
    fn default() -> Self {
        Self {
            text: ptr::null_mut(),
            detected_lang: ptr::null_mut(),
        }
    }
}

fn to_c_string(s: &str) -> *mut c_char {
    let clean: String = s.chars().map(|c| if c == '\0' { ' ' } else { c }).collect();
    match CString::new(clean) {
        Ok(cs) => cs.into_raw(),
        Err(_) => ptr::null_mut(),
    }
}

unsafe fn set_error(error_out: *mut *mut c_char, msg: &str) {
    if !error_out.is_null() {
        *error_out = to_c_string(msg);
    }
}

unsafe fn cstr_to_str<'a>(ptr: *const c_char) -> Option<&'a str> {
    if ptr.is_null() {
        return None;
    }
    CStr::from_ptr(ptr).to_str().ok()
}

fn parse_langs(lang_mode: Option<&str>) -> &'static [&'static str] {
    match lang_mode.unwrap_or("ru_en").trim() {
        "ru" | "ru_only" => &["ru"],
        "en" | "en_only" => &["en"],
        _ => &["ru", "en"],
    }
}

#[no_mangle]
pub unsafe extern "C" fn awoo_engine_create(
    models_dir: *const c_char,
    threads: u32,
    error_out: *mut *mut c_char,
) -> *mut AwooEngine {
    if !error_out.is_null() {
        *error_out = ptr::null_mut();
    }
    let result = catch_unwind(AssertUnwindSafe(|| {
        let Some(dir_str) = cstr_to_str(models_dir) else {
            set_error(error_out, "models_dir is null or invalid UTF-8");
            return ptr::null_mut();
        };
        match IosAsrEngine::new(Path::new(dir_str), threads.max(1) as usize) {
            Ok(inner) => Box::into_raw(Box::new(AwooEngine { inner })),
            Err(err) => {
                set_error(error_out, &err);
                ptr::null_mut()
            }
        }
    }));

    match result {
        Ok(ptr) => ptr,
        Err(_) => {
            set_error(error_out, "panic in awoo_engine_create");
            ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn awoo_engine_destroy(engine: *mut AwooEngine) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if !engine.is_null() {
            drop(Box::from_raw(engine));
        }
    }));
}

#[no_mangle]
pub unsafe extern "C" fn awoo_engine_start(
    engine: *mut AwooEngine,
    lang_mode: *const c_char,
    start_lang: *const c_char,
    beam: u32,
    strip_ellipsis: bool,
    strip_period: bool,
    replacements_toml: *const c_char,
) -> i32 {
    let result = catch_unwind(AssertUnwindSafe(|| {
        let Some(engine_ref) = engine.as_ref() else {
            return -1;
        };
        let langs = parse_langs(cstr_to_str(lang_mode));
        let start = cstr_to_str(start_lang)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_default();
        let toml_str = cstr_to_str(replacements_toml).unwrap_or("");
        let replacements = ReplacementEngine::from_toml(toml_str);

        match engine_ref.inner.start(
            langs,
            start,
            beam.max(1) as usize,
            strip_ellipsis,
            strip_period,
            replacements,
        ) {
            Ok(()) => 0,
            Err(_) => -1,
        }
    }));
    result.unwrap_or(-1)
}

#[no_mangle]
pub unsafe extern "C" fn awoo_engine_push_audio(
    engine: *mut AwooEngine,
    samples: *const f32,
    count: usize,
) -> AwooPushResult {
    let result = catch_unwind(AssertUnwindSafe(|| {
        let Some(engine_ref) = engine.as_ref() else {
            return AwooPushResult::default();
        };
        let slice = if samples.is_null() || count == 0 {
            &[][..]
        } else {
            std::slice::from_raw_parts(samples, count)
        };
        match engine_ref.inner.push_audio(slice.to_vec()) {
            Ok(out) => AwooPushResult {
                partial_text: to_c_string(&out.partial_text),
                speech_prob: out.speech_prob,
                silence_ms: out.silence_ms,
                heard_speech: out.heard_speech,
                eou_triggered: out.eou_triggered,
            },
            Err(_) => AwooPushResult::default(),
        }
    }));
    result.unwrap_or_default()
}

#[no_mangle]
pub unsafe extern "C" fn awoo_push_result_free(res: AwooPushResult) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        awoo_string_free(res.partial_text);
    }));
}

#[no_mangle]
pub unsafe extern "C" fn awoo_engine_finish(engine: *mut AwooEngine) -> AwooFinishResult {
    let result = catch_unwind(AssertUnwindSafe(|| {
        let Some(engine_ref) = engine.as_ref() else {
            return AwooFinishResult::default();
        };
        match engine_ref.inner.finish() {
            Ok(out) => AwooFinishResult {
                text: to_c_string(&out.text),
                detected_lang: out
                    .detected_lang
                    .as_deref()
                    .map(to_c_string)
                    .unwrap_or(ptr::null_mut()),
            },
            Err(_) => AwooFinishResult::default(),
        }
    }));
    result.unwrap_or_default()
}

#[no_mangle]
pub unsafe extern "C" fn awoo_finish_result_free(res: AwooFinishResult) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        awoo_string_free(res.text);
        awoo_string_free(res.detected_lang);
    }));
}

#[no_mangle]
pub unsafe extern "C" fn awoo_engine_cancel(engine: *mut AwooEngine) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if let Some(engine_ref) = engine.as_ref() {
            engine_ref.inner.cancel();
        }
    }));
}

#[no_mangle]
pub unsafe extern "C" fn awoo_gunzip_file(
    src_gz_path: *const c_char,
    dst_path: *const c_char,
    error_out: *mut *mut c_char,
) -> i32 {
    if !error_out.is_null() {
        *error_out = ptr::null_mut();
    }
    let result = catch_unwind(AssertUnwindSafe(|| {
        let Some(src) = cstr_to_str(src_gz_path) else {
            set_error(error_out, "src_gz_path is null or invalid UTF-8");
            return -1;
        };
        let Some(dst) = cstr_to_str(dst_path) else {
            set_error(error_out, "dst_path is null or invalid UTF-8");
            return -1;
        };
        match gunzip_file(Path::new(src), Path::new(dst)) {
            Ok(()) => 0,
            Err(err) => {
                set_error(error_out, &err);
                -1
            }
        }
    }));
    match result {
        Ok(rc) => rc,
        Err(_) => {
            set_error(error_out, "panic in awoo_gunzip_file");
            -1
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn awoo_string_free(ptr: *mut c_char) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if !ptr.is_null() {
            drop(CString::from_raw(ptr));
        }
    }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use std::env;
    use std::fs::{self, File};
    use std::io::Write;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn ffi_null_pointers_are_safe() {
        unsafe {
            let mut err: *mut c_char = ptr::null_mut();
            let engine = awoo_engine_create(ptr::null(), 2, &mut err);
            assert!(engine.is_null());
            assert!(!err.is_null());
            awoo_string_free(err);

            assert_eq!(
                awoo_engine_start(
                    ptr::null_mut(),
                    ptr::null(),
                    ptr::null(),
                    4,
                    true,
                    true,
                    ptr::null()
                ),
                -1
            );
            let push = awoo_engine_push_audio(ptr::null_mut(), ptr::null(), 0);
            assert!(push.partial_text.is_null());
            awoo_push_result_free(push);

            let finish = awoo_engine_finish(ptr::null_mut());
            assert!(finish.text.is_null());
            assert!(finish.detected_lang.is_null());
            awoo_finish_result_free(finish);

            awoo_engine_cancel(ptr::null_mut());
            awoo_engine_destroy(ptr::null_mut());
            awoo_string_free(ptr::null_mut());
        }
    }

    #[test]
    fn ffi_gunzip_roundtrip() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("time")
            .as_nanos();
        let dir = env::temp_dir().join(format!("awoo-ffi-gz-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();

        let src_gz = dir.join("test.gz");
        let dst = dir.join("out.bin");
        let payload = b"tinyasr-ios-ffi-gunzip-check";
        {
            let f = File::create(&src_gz).unwrap();
            let mut enc = GzEncoder::new(f, Compression::fast());
            enc.write_all(payload).unwrap();
            enc.finish().unwrap();
        }

        let c_src = CString::new(src_gz.to_string_lossy().as_ref()).unwrap();
        let c_dst = CString::new(dst.to_string_lossy().as_ref()).unwrap();
        unsafe {
            let mut err: *mut c_char = ptr::null_mut();
            let rc = awoo_gunzip_file(c_src.as_ptr(), c_dst.as_ptr(), &mut err);
            assert_eq!(rc, 0);
            assert!(err.is_null());
        }
        assert_eq!(fs::read(&dst).unwrap(), payload);

        let _ = fs::remove_dir_all(&dir);
    }
}
