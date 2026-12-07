use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use tinyasr::{Event, Files, Models, Options, Session, Transcription, Word, DEFAULT_BEAM, SAMPLE_RATE};

const ASR_FILE: &str = "en-ru-uk.tzf";
const VAD_FILE: &str = "silero_vad.onnx";

struct CliArgs {
    models_dir: Option<PathBuf>,
    langs: Vec<String>,
    beam: usize,
    threads: usize,
    chunk_ms: usize,
    wav_path: PathBuf,
}

fn print_usage(prog: &str) {
    eprintln!(
        "Usage: {prog} [--models-dir <dir>] [--langs <ru,en>] [--beam <n>] [--threads <n>] [--chunk-ms <ms>] <wav_path>"
    );
}

fn parse_args() -> Result<CliArgs, String> {
    let mut args = env::args();
    let prog = args.next().unwrap_or_else(|| "tinyasr-cli".to_string());

    let mut models_dir = None;
    let mut langs = vec!["ru".to_string(), "en".to_string()];
    let mut beam = DEFAULT_BEAM;
    let mut threads = 4usize;
    let mut chunk_ms = 80usize;
    let mut wav_path: Option<PathBuf> = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                print_usage(&prog);
                std::process::exit(0);
            }
            "--models-dir" => {
                let val = args
                    .next()
                    .ok_or_else(|| "--models-dir requires a directory argument".to_string())?;
                models_dir = Some(PathBuf::from(val));
            }
            "--langs" => {
                let val = args
                    .next()
                    .ok_or_else(|| "--langs requires a comma-separated list".to_string())?;
                langs = val
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .collect();
            }
            "--beam" => {
                let val = args
                    .next()
                    .ok_or_else(|| "--beam requires an integer".to_string())?;
                beam = val.parse::<usize>().map_err(|e| format!("invalid --beam: {e}"))?;
            }
            "--threads" => {
                let val = args
                    .next()
                    .ok_or_else(|| "--threads requires an integer".to_string())?;
                threads = val
                    .parse::<usize>()
                    .map_err(|e| format!("invalid --threads: {e}"))?;
            }
            "--chunk-ms" => {
                let val = args
                    .next()
                    .ok_or_else(|| "--chunk-ms requires an integer".to_string())?;
                chunk_ms = val
                    .parse::<usize>()
                    .map_err(|e| format!("invalid --chunk-ms: {e}"))?;
            }
            _ if arg.starts_with('-') => {
                return Err(format!("unknown option: {arg}"));
            }
            _ => {
                if wav_path.is_some() {
                    return Err(format!("unexpected extra positional argument: {arg}"));
                }
                wav_path = Some(PathBuf::from(arg));
            }
        }
    }

    let wav_path = wav_path.ok_or_else(|| {
        print_usage(&prog);
        "missing <wav_path>".to_string()
    })?;

    Ok(CliArgs {
        models_dir,
        langs,
        beam: beam.max(1),
        threads: threads.max(1),
        chunk_ms: chunk_ms.max(10),
        wav_path,
    })
}

fn has_models(dir: &Path) -> bool {
    dir.join(ASR_FILE).is_file() && dir.join(VAD_FILE).is_file()
}

fn resolve_models_dir(cli_dir: Option<&Path>) -> Result<PathBuf, String> {
    let mut candidates: Vec<(&str, PathBuf)> = Vec::new();

    if let Some(dir) = cli_dir {
        candidates.push(("--models-dir", dir.to_path_buf()));
    }
    if let Some(env_dir) = env::var_os("DICTATOR_MODELS_DIR") {
        if !env_dir.is_empty() {
            candidates.push(("DICTATOR_MODELS_DIR", PathBuf::from(env_dir)));
        }
    }
    if let Ok(exe_path) = env::current_exe() {
        if let Some(exe_dir) = exe_path.parent() {
            candidates.push(("<exe_dir>/models", exe_dir.join("models")));
        }
    }
    candidates.push(("./models", PathBuf::from("models")));
    if let Some(local_app_data) = env::var_os("LOCALAPPDATA") {
        if !local_app_data.is_empty() {
            candidates.push((
                "%LOCALAPPDATA%\\Dictator\\models",
                PathBuf::from(local_app_data).join("Dictator").join("models"),
            ));
        }
    }

    for (source, dir) in &candidates {
        if has_models(dir) {
            eprintln!("[models] resolved from {source}: {}", dir.display());
            return Ok(dir.clone());
        }
    }

    let searched: Vec<String> = candidates
        .iter()
        .map(|(src, p)| format!("  - {src}: {}", p.display()))
        .collect();
    Err(format!(
        "Could not find {ASR_FILE} and {VAD_FILE} in any candidate directory:\n{}",
        searched.join("\n")
    ))
}

fn read_u16_le(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

fn read_u32_le(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

/// Reads a 16-bit PCM WAV file and converts it to 16 kHz mono f32 samples in [-1.0, 1.0].
fn load_wav_16k_mono(path: &Path) -> Result<(Vec<f32>, u32, u16), String> {
    let data = fs::read(path).map_err(|e| format!("failed to read WAV {}: {e}", path.display()))?;
    if data.len() < 12 || &data[0..4] != b"RIFF" || &data[8..12] != b"WAVE" {
        return Err(format!("{} is not a valid RIFF/WAVE file", path.display()));
    }

    let mut offset = 12usize;
    let mut audio_format: Option<u16> = None;
    let mut channels: Option<u16> = None;
    let mut sample_rate: Option<u32> = None;
    let mut bits_per_sample: Option<u16> = None;
    let mut pcm_bytes: Option<&[u8]> = None;

    while offset + 8 <= data.len() {
        let chunk_id = &data[offset..offset + 4];
        let chunk_size = read_u32_le(&data, offset + 4) as usize;
        let payload_start = offset + 8;
        let payload_end = payload_start.saturating_add(chunk_size).min(data.len());
        let payload = &data[payload_start..payload_end];

        if chunk_id == b"fmt " {
            if payload.len() < 16 {
                return Err("WAV fmt chunk is too short".to_string());
            }
            let fmt_tag = read_u16_le(payload, 0);
            let ch = read_u16_le(payload, 2);
            let sr = read_u32_le(payload, 4);
            let bps = read_u16_le(payload, 14);
            // WAVE_FORMAT_EXTENSIBLE (0xFFFE) with PCM subformat GUID starting with 0x0001
            let resolved_fmt = if fmt_tag == 0xFFFE && payload.len() >= 26 {
                read_u16_le(payload, 24)
            } else {
                fmt_tag
            };
            audio_format = Some(resolved_fmt);
            channels = Some(ch);
            sample_rate = Some(sr);
            bits_per_sample = Some(bps);
        } else if chunk_id == b"data" {
            pcm_bytes = Some(payload);
        }

        // RIFF chunks are word-aligned (padded to even size)
        let padded = chunk_size + (chunk_size & 1);
        offset = payload_start.saturating_add(padded);
    }

    let audio_format = audio_format.ok_or_else(|| "missing WAV fmt chunk".to_string())?;
    let channels = channels.ok_or_else(|| "missing WAV channel count".to_string())?;
    let sample_rate = sample_rate.ok_or_else(|| "missing WAV sample rate".to_string())?;
    let bits_per_sample =
        bits_per_sample.ok_or_else(|| "missing WAV bits per sample".to_string())?;
    let pcm_bytes = pcm_bytes.ok_or_else(|| "missing WAV data chunk".to_string())?;

    if audio_format != 1 {
        return Err(format!(
            "unsupported WAV audio format {audio_format} (expected 1 = PCM)"
        ));
    }
    if bits_per_sample != 16 {
        return Err(format!(
            "unsupported WAV bit depth {bits_per_sample} (expected 16-bit PCM)"
        ));
    }
    if channels == 0 || sample_rate == 0 {
        return Err("invalid WAV channel count or sample rate".to_string());
    }

    let frame_bytes = channels as usize * 2;
    let frame_count = pcm_bytes.len() / frame_bytes;
    let mut mono = Vec::with_capacity(frame_count);
    let ch_f = channels as f32;

    for frame in 0..frame_count {
        let base = frame * frame_bytes;
        let mut sum = 0.0f32;
        for ch in 0..channels as usize {
            let idx = base + ch * 2;
            let s = i16::from_le_bytes([pcm_bytes[idx], pcm_bytes[idx + 1]]);
            sum += f32::from(s) / 32768.0;
        }
        mono.push((sum / ch_f).clamp(-1.0, 1.0));
    }

    let resampled = if sample_rate == SAMPLE_RATE {
        mono
    } else {
        resample_linear(&mono, sample_rate, SAMPLE_RATE)
    };

    Ok((resampled, sample_rate, channels))
}

fn resample_linear(input: &[f32], src_rate: u32, dst_rate: u32) -> Vec<f32> {
    if input.is_empty() || src_rate == dst_rate {
        return input.to_vec();
    }
    let out_len = ((input.len() as u64 * dst_rate as u64) / src_rate as u64).max(1) as usize;
    let ratio = src_rate as f64 / dst_rate as f64;
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let pos = i as f64 * ratio;
        let idx = pos.floor() as usize;
        let frac = (pos - idx as f64) as f32;
        let s0 = input.get(idx).copied().unwrap_or(0.0);
        let s1 = input.get(idx + 1).copied().unwrap_or(s0);
        out.push(s0 + (s1 - s0) * frac);
    }
    out
}

fn format_words(words: &[Word]) -> String {
    let mut out = String::new();
    for w in words {
        if !out.is_empty() && !w.join {
            out.push(' ');
        }
        out.push_str(&w.text);
    }
    out
}

fn apply_events(committed: &mut Vec<Word>, events: Vec<Event>, label: &str) {
    for ev in events {
        match ev {
            Event::Commit(words) => {
                committed.extend(words);
            }
            Event::Replace(words) => {
                *committed = words;
            }
            Event::Partial { open, tail } => {
                let mut combined = committed.clone();
                combined.extend(open);
                combined.extend(tail);
                println!("[partial:{label}] {}", format_words(&combined));
            }
            Event::Language(lang) => {
                println!("[lang:{label}] {lang}");
            }
            Event::Eou { at, p } => {
                println!("[eou:{label}] at={at:.2}s p={p:.3}");
            }
        }
    }
}

fn main() {
    if let Err(err) = run() {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let args = parse_args()?;
    let models_dir = resolve_models_dir(args.models_dir.as_deref())?;

    let load_start = Instant::now();
    let asr_bytes = fs::read(models_dir.join(ASR_FILE))
        .map_err(|e| format!("failed to read {ASR_FILE}: {e}"))?;
    let vad_bytes = fs::read(models_dir.join(VAD_FILE))
        .map_err(|e| format!("failed to read {VAD_FILE}: {e}"))?;
    let mut models = Models::load(Files {
        asr: &asr_bytes,
        vad: &vad_bytes,
    })
    .map_err(|e| format!("Models::load failed: {e}"))?;
    models.set_threads(args.threads);
    println!(
        "[models] loaded in {:.3}s (threads={}, chunk_ms={}, available_langs={:?})",
        load_start.elapsed().as_secs_f64(),
        args.threads,
        models.chunk_ms(),
        models.langs()
    );

    let (audio, orig_rate, orig_ch) = load_wav_16k_mono(&args.wav_path)?;
    let audio_secs = audio.len() as f64 / SAMPLE_RATE as f64;
    println!(
        "[audio] {} ({orig_rate} Hz, {orig_ch} ch -> 16000 Hz mono, {} samples, {audio_secs:.3}s)",
        args.wav_path.display(),
        audio.len()
    );

    let lang_refs: Vec<&str> = args.langs.iter().map(String::as_str).collect();

    // 1. Streaming pass
    let chunk_samples = (SAMPLE_RATE as usize * args.chunk_ms) / 1000;
    let stream_start = Instant::now();
    let mut session = Session::new(
        &models,
        &lang_refs,
        Options {
            beam: args.beam,
            ..Default::default()
        },
    );
    let mut committed = Vec::new();
    for (idx, chunk) in audio.chunks(chunk_samples).enumerate() {
        let events = session.push(chunk);
        apply_events(&mut committed, events, &format!("chunk#{idx}"));
    }
    let final_events = session.finish();
    apply_events(&mut committed, final_events, "finish");
    let stream_wall = stream_start.elapsed().as_secs_f64();
    let stream_rtf = if audio_secs > 0.0 {
        stream_wall / audio_secs
    } else {
        0.0
    };
    let stream_text = format_words(&committed);
    println!("\n=== STREAMING RESULT ===");
    println!("Lang      : {}", session.lang());
    println!("Wall time : {stream_wall:.3}s (RTF: {stream_rtf:.4})");
    println!("Transcript: {stream_text}");

    // 2. Offline pass for comparison
    let offline_start = Instant::now();
    let mut transcription = Transcription::new(&models, &audio, &lang_refs, args.beam);
    let mut offline_words = Vec::new();
    for piece in &mut transcription {
        offline_words.extend(piece);
    }
    let offline_wall = offline_start.elapsed().as_secs_f64();
    let offline_rtf = if audio_secs > 0.0 {
        offline_wall / audio_secs
    } else {
        0.0
    };
    let offline_text = format_words(&offline_words);
    println!("\n=== OFFLINE RESULT ===");
    println!("Lang      : {}", transcription.lang());
    println!("Wall time : {offline_wall:.3}s (RTF: {offline_rtf:.4})");
    println!("Transcript: {offline_text}");

    Ok(())
}
