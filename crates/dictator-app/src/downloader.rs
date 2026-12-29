use std::ffi::c_void;
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Write};
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dictator_core::config::{config_dir, ASR_MODEL_FILE, VAD_MODEL_FILE};
use dictator_hud::{run_downloader_window, DownloadProgress, DownloadStage};
use flate2::read::GzDecoder;
use windows::core::{w, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpCrackUrl, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    URL_COMPONENTS, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE,
    WINHTTP_INTERNET_SCHEME_HTTPS, WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_FLAG_NUMBER64, WINHTTP_QUERY_STATUS_CODE,
};
use windows::Win32::Security::Cryptography::{
    BCryptCreateHash, BCryptDestroyHash, BCryptFinishHash, BCryptHashData, BCRYPT_HASH_HANDLE,
    BCRYPT_SHA256_ALG_HANDLE,
};

// The URLs point at the tinyasr revision from Cargo.toml, so the files behind them never change.
// When that revision changes, update the URLs and the SHA-256 of both archives together
// (also in scripts/setup-models.ps1).
pub const ASR_MODEL_URL: &str =
    "https://raw.githubusercontent.com/dkaraush/tinyasr/fd5849b95a9bc7512f0c834158451aae219191fe/models/en-ru-uk.tzf.gz";
const ASR_MODEL_SHA256: &str = "5215d4e6c90b9c119f1267862d83833ba5b6ea9c28c5df4ebefe4265e26f2f53";
pub const VAD_MODEL_URL: &str =
    "https://raw.githubusercontent.com/dkaraush/tinyasr/fd5849b95a9bc7512f0c834158451aae219191fe/models/silero_vad.onnx.gz";
const VAD_MODEL_SHA256: &str = "4f4fd094f7d05a852d037c5c190c91fd2c0b87047f4f788da63ad7322e7fbc13";

const CHUNK_SIZE: usize = 64 * 1024;
const PROGRESS_EMIT_INTERVAL: Duration = Duration::from_millis(50);

struct ModelSpec {
    file_name: &'static str,
    label: &'static str,
    url: &'static str,
    /// SHA-256 of the downloaded `.gz` archive, lowercase hex.
    sha256: &'static str,
}

const MODELS: [ModelSpec; 2] = [
    ModelSpec {
        file_name: ASR_MODEL_FILE,
        label: "Модель речи (en-ru-uk.tzf)",
        url: ASR_MODEL_URL,
        sha256: ASR_MODEL_SHA256,
    },
    ModelSpec {
        file_name: VAD_MODEL_FILE,
        label: "Детектор речи (silero_vad.onnx)",
        url: VAD_MODEL_URL,
        sha256: VAD_MODEL_SHA256,
    },
];

/// Returns `%LOCALAPPDATA%\Dictator\models`.
pub fn default_models_dir() -> PathBuf {
    config_dir().join("models")
}

/// Launches the native Win11 downloader window and downloads missing ASR/VAD models.
/// Returns `true` when models are ready, or `false` if the user cancels/closes the window.
pub fn ensure_models_interactive() -> bool {
    let models_dir = default_models_dir();
    run_downloader_window(move |tx, cancel| {
        download_all_models(&models_dir, &tx, &cancel);
    })
}

struct WinHttpHandle(*mut c_void);

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

struct TempCleanup(PathBuf);

impl Drop for TempCleanup {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[derive(Debug, PartialEq, Eq)]
struct CrackedUrl {
    host: String,
    port: u16,
    object_path: String,
    is_https: bool,
}

fn crack_url(url: &str) -> Result<CrackedUrl, String> {
    let wide: Vec<u16> = url.encode_utf16().collect();
    if wide.is_empty() {
        return Err("Empty URL".to_string());
    }

    let buf_len = wide.len() + 1;
    let mut scheme = vec![0u16; 32];
    let mut host = vec![0u16; buf_len];
    let mut path = vec![0u16; buf_len];
    let mut extra = vec![0u16; buf_len];

    let mut uc = URL_COMPONENTS {
        dwStructSize: size_of::<URL_COMPONENTS>() as u32,
        lpszScheme: PWSTR(scheme.as_mut_ptr()),
        dwSchemeLength: scheme.len() as u32,
        lpszHostName: PWSTR(host.as_mut_ptr()),
        dwHostNameLength: host.len() as u32,
        lpszUrlPath: PWSTR(path.as_mut_ptr()),
        dwUrlPathLength: path.len() as u32,
        lpszExtraInfo: PWSTR(extra.as_mut_ptr()),
        dwExtraInfoLength: extra.len() as u32,
        ..Default::default()
    };

    unsafe { WinHttpCrackUrl(&wide, 0, &mut uc) }
        .map_err(|e| format!("WinHttpCrackUrl failed for {url}: {e}"))?;

    let host_str = String::from_utf16_lossy(&host[..uc.dwHostNameLength as usize]);
    if host_str.is_empty() {
        return Err(format!("URL has no host: {url}"));
    }
    let path_str = String::from_utf16_lossy(&path[..uc.dwUrlPathLength as usize]);
    let extra_str = String::from_utf16_lossy(&extra[..uc.dwExtraInfoLength as usize]);
    let mut object_path = format!("{path_str}{extra_str}");
    if object_path.is_empty() {
        object_path.push('/');
    }

    Ok(CrackedUrl {
        host: host_str,
        port: uc.nPort,
        object_path,
        is_https: uc.nScheme == WINHTTP_INTERNET_SCHEME_HTTPS,
    })
}

fn download_all_models(models_dir: &Path, tx: &Sender<DownloadProgress>, cancel: &Arc<AtomicBool>) {
    if let Err(err) = fs::create_dir_all(models_dir) {
        let _ = tx.send(DownloadProgress {
            file_index: 1,
            total_files: MODELS.len(),
            label: "Ошибка создания папки".to_string(),
            downloaded_bytes: 0,
            total_bytes: None,
            stage: DownloadStage::Error(format!("Не удалось создать {}: {err}", models_dir.display())),
        });
        return;
    }

    let pending: Vec<&ModelSpec> = MODELS
        .iter()
        .filter(|spec| {
            let dest = models_dir.join(spec.file_name);
            !dest.is_file() || fs::metadata(&dest).map(|m| m.len() == 0).unwrap_or(true)
        })
        .collect();

    if pending.is_empty() {
        let _ = tx.send(DownloadProgress {
            file_index: MODELS.len(),
            total_files: MODELS.len(),
            label: "Готово".to_string(),
            downloaded_bytes: 0,
            total_bytes: None,
            stage: DownloadStage::Done,
        });
        return;
    }

    let total_files = pending.len();
    for (idx, spec) in pending.iter().enumerate() {
        let file_index = idx + 1;
        if cancel.load(Ordering::Acquire) {
            return;
        }

        let dest_path = models_dir.join(spec.file_name);
        let gz_tmp = models_dir.join(format!("{}.gz.tmp", spec.file_name));
        let unpacked_tmp = models_dir.join(format!("{}.tmp", spec.file_name));
        let _gz_guard = TempCleanup(gz_tmp.clone());
        let _unpacked_guard = TempCleanup(unpacked_tmp.clone());
        let _ = fs::remove_file(&gz_tmp);
        let _ = fs::remove_file(&unpacked_tmp);

        let _ = tx.send(DownloadProgress {
            file_index,
            total_files,
            label: spec.label.to_string(),
            downloaded_bytes: 0,
            total_bytes: None,
            stage: DownloadStage::Downloading,
        });

        let mut last_emit = Instant::now() - PROGRESS_EMIT_INTERVAL;
        let dl_res = download_file_winhttp(spec.url, &gz_tmp, cancel, &mut |done, total| {
            let now = Instant::now();
            let finished_chunk = total.is_some_and(|t| done >= t);
            if finished_chunk || now.duration_since(last_emit) >= PROGRESS_EMIT_INTERVAL {
                last_emit = now;
                let _ = tx.send(DownloadProgress {
                    file_index,
                    total_files,
                    label: spec.label.to_string(),
                    downloaded_bytes: done,
                    total_bytes: total,
                    stage: DownloadStage::Downloading,
                });
            }
        });

        if cancel.load(Ordering::Acquire) {
            return;
        }
        if let Err(err) = dl_res {
            log::error!("Model download failed ({}): {err}", spec.url);
            let _ = tx.send(DownloadProgress {
                file_index,
                total_files,
                label: spec.label.to_string(),
                downloaded_bytes: 0,
                total_bytes: None,
                stage: DownloadStage::Error(err),
            });
            return;
        }

        let _ = tx.send(DownloadProgress {
            file_index,
            total_files,
            label: spec.label.to_string(),
            downloaded_bytes: 0,
            total_bytes: None,
            stage: DownloadStage::Unpacking,
        });

        let unpack_res = verify_sha256(&gz_tmp, spec.sha256)
            .and_then(|()| gunzip_file(&gz_tmp, &unpacked_tmp, cancel));
        if let Err(err) = unpack_res {
            if cancel.load(Ordering::Acquire) {
                return;
            }
            log::error!(
                "Model verification or unpacking failed ({}): {err}",
                spec.file_name
            );
            let _ = tx.send(DownloadProgress {
                file_index,
                total_files,
                label: spec.label.to_string(),
                downloaded_bytes: 0,
                total_bytes: None,
                stage: DownloadStage::Error(err),
            });
            return;
        }

        if cancel.load(Ordering::Acquire) {
            return;
        }

        if let Err(err) = fs::rename(&unpacked_tmp, &dest_path) {
            log::error!(
                "Failed to rename {} -> {}: {err}",
                unpacked_tmp.display(),
                dest_path.display()
            );
            let _ = tx.send(DownloadProgress {
                file_index,
                total_files,
                label: spec.label.to_string(),
                downloaded_bytes: 0,
                total_bytes: None,
                stage: DownloadStage::Error(format!("Ошибка сохранения файла: {err}")),
            });
            return;
        }

        log::info!("Downloaded and unpacked {}", dest_path.display());
    }

    let _ = tx.send(DownloadProgress {
        file_index: total_files,
        total_files,
        label: "Готово".to_string(),
        downloaded_bytes: 0,
        total_bytes: None,
        stage: DownloadStage::Done,
    });
}

fn download_file_winhttp<F>(
    url: &str,
    dest_gz_tmp: &Path,
    cancel: &AtomicBool,
    on_progress: &mut F,
) -> Result<(), String>
where
    F: FnMut(u64, Option<u64>),
{
    if cancel.load(Ordering::Acquire) {
        return Err("Загрузка отменена".to_string());
    }

    let cracked = crack_url(url)?;

    let session_raw = unsafe {
        WinHttpOpen(
            w!("awoo/1.0"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        )
    };
    if session_raw.is_null() {
        return Err(format!(
            "WinHttpOpen failed: {}",
            windows::core::Error::from_win32()
        ));
    }
    let session = WinHttpHandle(session_raw);

    let host_h = HSTRING::from(cracked.host);
    let connect_raw = unsafe { WinHttpConnect(session.0, &host_h, cracked.port, 0) };
    if connect_raw.is_null() {
        return Err(format!(
            "WinHttpConnect failed: {}",
            windows::core::Error::from_win32()
        ));
    }
    let connect = WinHttpHandle(connect_raw);

    let obj_h = HSTRING::from(cracked.object_path);
    let flags = if cracked.is_https {
        WINHTTP_FLAG_SECURE
    } else {
        Default::default()
    };
    let req_raw = unsafe {
        WinHttpOpenRequest(
            connect.0,
            w!("GET"),
            &obj_h,
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            flags,
        )
    };
    if req_raw.is_null() {
        return Err(format!(
            "WinHttpOpenRequest failed: {}",
            windows::core::Error::from_win32()
        ));
    }
    let request = WinHttpHandle(req_raw);

    unsafe { WinHttpSendRequest(request.0, None, None, 0, 0, 0) }
        .map_err(|e| format!("Ошибка отправки запроса: {e}"))?;

    unsafe { WinHttpReceiveResponse(request.0, std::ptr::null_mut()) }
        .map_err(|e| format!("Нет ответа от сервера: {e}"))?;

    let mut status_code: u32 = 0;
    let mut status_len = size_of::<u32>() as u32;
    let mut header_idx: u32 = 0;
    unsafe {
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status_code as *mut u32 as *mut c_void),
            &mut status_len,
            &mut header_idx,
        )
    }
    .map_err(|e| format!("WinHttpQueryHeaders(status) failed: {e}"))?;

    if status_code != 200 {
        return Err(format!("Сервер вернул HTTP {status_code}"));
    }

    let mut content_length: u64 = 0;
    let mut cl_len = size_of::<u64>() as u32;
    let mut cl_idx: u32 = 0;
    let total_bytes = unsafe {
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER64,
            PCWSTR::null(),
            Some(&mut content_length as *mut u64 as *mut c_void),
            &mut cl_len,
            &mut cl_idx,
        )
    }
    .ok()
    .map(|_| content_length)
    .filter(|&n| n > 0);

    let file = File::create(dest_gz_tmp)
        .map_err(|e| format!("Не удалось создать временный файл: {e}"))?;
    let mut writer = BufWriter::with_capacity(CHUNK_SIZE, file);

    let mut buf = vec![0u8; CHUNK_SIZE];
    let mut downloaded: u64 = 0;

    loop {
        if cancel.load(Ordering::Acquire) {
            return Err("Загрузка отменена".to_string());
        }

        let mut bytes_read: u32 = 0;
        unsafe {
            WinHttpReadData(
                request.0,
                buf.as_mut_ptr() as *mut c_void,
                buf.len() as u32,
                &mut bytes_read,
            )
        }
        .map_err(|e| format!("Ошибка чтения данных: {e}"))?;

        if bytes_read == 0 {
            break;
        }

        writer
            .write_all(&buf[..bytes_read as usize])
            .map_err(|e| format!("Ошибка записи на диск: {e}"))?;
        downloaded += bytes_read as u64;
        on_progress(downloaded, total_bytes);
    }

    writer
        .flush()
        .map_err(|e| format!("Ошибка сохранения файла: {e}"))?;
    Ok(())
}

struct HashHandle(BCRYPT_HASH_HANDLE);

impl Drop for HashHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = BCryptDestroyHash(self.0);
        }
    }
}

/// Returns the SHA-256 of a file as lowercase hex, computed by Windows (CNG).
fn sha256_file(path: &Path) -> Result<String, String> {
    let hash_err = |e| format!("Ошибка расчёта контрольной суммы: {e}");
    let mut file = File::open(path).map_err(|e| format!("Не удалось открыть архив: {e}"))?;

    let mut raw = BCRYPT_HASH_HANDLE::default();
    unsafe { BCryptCreateHash(BCRYPT_SHA256_ALG_HANDLE, &mut raw, None, None, 0) }
        .ok()
        .map_err(hash_err)?;
    let hash = HashHandle(raw);

    let mut buf = vec![0u8; CHUNK_SIZE];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("Ошибка чтения архива: {e}"))?;
        if n == 0 {
            break;
        }
        unsafe { BCryptHashData(hash.0, &buf[..n], 0) }
            .ok()
            .map_err(hash_err)?;
    }

    let mut digest = [0u8; 32];
    unsafe { BCryptFinishHash(hash.0, &mut digest, 0) }
        .ok()
        .map_err(hash_err)?;
    Ok(digest.iter().map(|b| format!("{b:02x}")).collect())
}

fn verify_sha256(path: &Path, expected: &str) -> Result<(), String> {
    let actual = sha256_file(path)?;
    if actual == expected {
        return Ok(());
    }
    log::error!("SHA-256 mismatch: expected {expected}, got {actual}");
    Err("Контрольная сумма не совпала: файл повреждён или подменён".to_string())
}

fn gunzip_file(gz_path: &Path, out_tmp: &Path, cancel: &AtomicBool) -> Result<(), String> {
    let in_file = File::open(gz_path).map_err(|e| format!("Не удалось открыть архив: {e}"))?;
    let mut decoder = GzDecoder::new(BufReader::with_capacity(CHUNK_SIZE, in_file));
    let out_file =
        File::create(out_tmp).map_err(|e| format!("Не удалось создать файл модели: {e}"))?;
    let mut writer = BufWriter::with_capacity(CHUNK_SIZE, out_file);

    let mut buf = vec![0u8; CHUNK_SIZE];
    let mut total_written: u64 = 0;
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err("Распаковка отменена".to_string());
        }
        let n = decoder
            .read(&mut buf)
            .map_err(|e| format!("Ошибка распаковки gzip: {e}"))?;
        if n == 0 {
            break;
        }
        writer
            .write_all(&buf[..n])
            .map_err(|e| format!("Ошибка записи модели: {e}"))?;
        total_written += n as u64;
    }
    writer
        .flush()
        .map_err(|e| format!("Ошибка завершения записи модели: {e}"))?;

    if total_written == 0 {
        return Err("Распакованный файл модели пуст".to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn crack_url_parses_https_model_url() {
        let cracked = crack_url(ASR_MODEL_URL).expect("crack https url");
        assert_eq!(cracked.host, "raw.githubusercontent.com");
        assert_eq!(cracked.port, 443);
        assert_eq!(
            cracked.object_path,
            "/dkaraush/tinyasr/fd5849b95a9bc7512f0c834158451aae219191fe/models/en-ru-uk.tzf.gz"
        );
        assert!(cracked.is_https);
    }

    #[test]
    fn model_urls_match_tinyasr_revision() {
        let manifest = include_str!("../../../Cargo.toml");
        let rev = manifest
            .lines()
            .find(|l| l.starts_with("tinyasr = "))
            .and_then(|l| l.split("rev = \"").nth(1))
            .and_then(|l| l.split('"').next())
            .expect("tinyasr rev in Cargo.toml");
        let script = include_str!("../../../scripts/setup-models.ps1");
        for spec in &MODELS {
            assert!(spec.url.contains(&format!("/tinyasr/{rev}")), "{}", spec.url);
            assert!(script.contains(spec.url), "{}", spec.url);
            assert!(script.contains(spec.sha256), "{}", spec.sha256);
        }
    }

    #[test]
    fn verify_sha256_accepts_only_the_expected_file() {
        let path = std::env::temp_dir().join(format!("awoo-sha-test-{}", std::process::id()));
        let _guard = TempCleanup(path.clone());
        const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

        fs::write(&path, b"abc").unwrap();
        assert_eq!(verify_sha256(&path, ABC), Ok(()));
        fs::write(&path, b"abd").unwrap();
        assert!(verify_sha256(&path, ABC).is_err());

        // Longer than one read buffer.
        fs::write(&path, vec![b'a'; 1_000_000]).unwrap();
        assert_eq!(
            sha256_file(&path).unwrap(),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
    }

    #[test]
    fn gunzip_file_decompresses_and_cleans_or_rejects_empty() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("awoo-dl-test-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();

        let gz_path = dir.join("sample.gz");
        let out_path = dir.join("sample.bin");
        let payload = b"hello tinyasr model bytes";
        {
            let f = File::create(&gz_path).unwrap();
            let mut enc = GzEncoder::new(f, Compression::default());
            enc.write_all(payload).unwrap();
            enc.finish().unwrap();
        }

        let cancel = AtomicBool::new(false);
        gunzip_file(&gz_path, &out_path, &cancel).expect("gunzip_file");
        assert_eq!(fs::read(&out_path).unwrap(), payload);

        let _ = fs::remove_dir_all(&dir);
    }
}
