//! Voice control: local speech-to-text, the microphone, and instant spoken commands.
//!
//! * **Speech engine.** sherpa-onnx, a prebuilt shared library loaded at run time with
//!   libloading, so nothing here compiles C++. The library and a model download on first use,
//!   only after the user agrees, are checked against the SHA-256 sums pinned below, and live in
//!   `<data>/voice`. Settings can delete them again.
//! * **Audio.** cpal captures the chosen (or default) microphone. Samples become 16 kHz mono
//!   (windowed-sinc resampling), pass a high-pass filter and a slow automatic gain for quiet
//!   microphones, and stay in memory: nothing is sent anywhere, and nothing is written to disk
//!   unless SERIKA_VOICE_DUMP names a folder (a debugging aid, off by default).
//! * **Endpointing.** An energy detector with an adaptive noise floor finds where speech starts
//!   and where a pause ends it. The streaming model gives partial text while you speak.
//! * **Accurate pass.** With the accurate English model (NVIDIA Parakeet TDT 0.6B), each finished
//!   phrase (from 300 ms before speech to 300 ms after it) is re-read on its own thread and that
//!   text replaces the streaming one. Live text and instant commands still come from the
//!   streaming model, so they are as quick as before.
//! * **Instant commands.** Short commands ("right", "jump", "hold left", "stop") are matched on
//!   the partial text and fire keys at once, with no model round trip.
//!
//! The same pipeline runs for the microphone and for WAV files (`serika voice transcribe`), so
//! tests and latency measurements go through the code the app uses.

use std::collections::VecDeque;
use std::ffi::{c_char, c_void, CStr, CString};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use crate::computer::{parse_combo, KeyCombo, KeyName, Modifier};

/// The rate every model here expects, and the rate the pipeline works at.
pub const SAMPLE_RATE: u32 = 16_000;
/// 20 ms frames for the detector and the meter.
const FRAME: usize = 320;
/// Audio kept from before speech starts, so the first syllable is not cut.
const PREROLL: usize = SAMPLE_RATE as usize * 3 / 10;

pub type Listener = Arc<dyn Fn(Value) + Send + Sync>;

// =============================================================================================
// Catalog: the engine and the models, with pinned checksums
// =============================================================================================

pub const ENGINE_VERSION: &str = "2.0.4";

pub struct EngineAsset {
    pub url: &'static str,
    pub sha256: &'static str,
    pub size: u64,
    /// Files taken from the archive's `lib/` folder.
    pub libs: &'static [&'static str],
    /// Loaded first, so the engine finds it (Windows also ships an older onnxruntime.dll).
    pub runtime_lib: &'static str,
    pub engine_lib: &'static str,
}

macro_rules! release {
    ($file:literal) => {
        concat!("https://github.com/k2-fsa/sherpa-onnx/releases/download/v2.0.4/", $file)
    };
}

#[cfg(all(windows, target_arch = "x86_64"))]
const ENGINE: Option<EngineAsset> = Some(EngineAsset {
    url: release!("sherpa-onnx-v2.0.4-win-x64-shared-MT-Release-no-tts-lib.tar.bz2"),
    sha256: "cb82aa455d4058ab68b64ba0db79f35aabc407c93b679608116555ea1b6a18ae",
    size: 8_477_986,
    libs: &["onnxruntime.dll", "onnxruntime_providers_shared.dll", "sherpa-onnx-c-api.dll"],
    runtime_lib: "onnxruntime.dll",
    engine_lib: "sherpa-onnx-c-api.dll",
});
#[cfg(all(windows, target_arch = "aarch64"))]
const ENGINE: Option<EngineAsset> = Some(EngineAsset {
    url: release!("sherpa-onnx-v2.0.4-win-arm64-shared-MT-Release-no-tts-lib.tar.bz2"),
    sha256: "e8a8f3968e0dc932a952adb926025eaad4c750f1c92505ff34f0c87af3a92133",
    size: 8_009_854,
    libs: &["onnxruntime.dll", "onnxruntime_providers_shared.dll", "sherpa-onnx-c-api.dll"],
    runtime_lib: "onnxruntime.dll",
    engine_lib: "sherpa-onnx-c-api.dll",
});
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
const ENGINE: Option<EngineAsset> = Some(EngineAsset {
    url: release!("sherpa-onnx-v2.0.4-osx-arm64-shared-no-tts-lib.tar.bz2"),
    sha256: "2862e2cbd00c5a94e1a939b48f56b9d15f3a7361535e63deb92937d1928539b5",
    size: 9_360_453,
    libs: &["libonnxruntime.dylib", "libsherpa-onnx-c-api.dylib"],
    runtime_lib: "libonnxruntime.dylib",
    engine_lib: "libsherpa-onnx-c-api.dylib",
});
#[cfg(all(target_os = "macos", target_arch = "x86_64"))]
const ENGINE: Option<EngineAsset> = Some(EngineAsset {
    url: release!("sherpa-onnx-v2.0.4-osx-x64-shared-no-tts-lib.tar.bz2"),
    sha256: "103ce1db60b4e30a4b2c52a9c852f8fb3c3376ebe808eff69f6063cd2bc377a4",
    size: 10_712_221,
    libs: &["libonnxruntime.dylib", "libsherpa-onnx-c-api.dylib"],
    runtime_lib: "libonnxruntime.dylib",
    engine_lib: "libsherpa-onnx-c-api.dylib",
});
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const ENGINE: Option<EngineAsset> = Some(EngineAsset {
    url: release!("sherpa-onnx-v2.0.4-linux-x64-shared-no-tts-lib.tar.bz2"),
    sha256: "dcf27991f0c4becbc631087df6bb7459ebd9a87cbf7d92d5fbd4c77a7ba61293",
    size: 10_496_079,
    libs: &["libonnxruntime.so", "libsherpa-onnx-c-api.so"],
    runtime_lib: "libonnxruntime.so",
    engine_lib: "libsherpa-onnx-c-api.so",
});
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const ENGINE: Option<EngineAsset> = Some(EngineAsset {
    url: release!("sherpa-onnx-v2.0.4-linux-aarch64-shared-cpu-lib.tar.bz2"),
    sha256: "1d2aa0aa974438cca101bb7cbf54995bf305ac0f6992d058f2b3fe29b5c2008c",
    size: 13_572_156,
    libs: &["libonnxruntime.so", "libsherpa-onnx-c-api.so"],
    runtime_lib: "libonnxruntime.so",
    engine_lib: "libsherpa-onnx-c-api.so",
});
#[cfg(not(any(
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
    all(target_os = "macos", any(target_arch = "x86_64", target_arch = "aarch64")),
    all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")),
)))]
const ENGINE: Option<EngineAsset> = None;

/// The engine build for this computer, if there is one.
pub fn engine_asset() -> Option<&'static EngineAsset> {
    const E: Option<EngineAsset> = ENGINE;
    static ASSET: Option<EngineAsset> = E;
    ASSET.as_ref()
}

#[derive(Debug)]
pub struct ModelFile {
    pub name: &'static str,
    pub url: &'static str,
    pub sha256: &'static str,
    pub size: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelKind {
    /// A streaming transducer: partial text while you speak.
    Streaming,
    /// Whisper: text for each finished phrase (any of its 99 languages).
    Whisper,
    /// A non-streaming NeMo transducer (NVIDIA Parakeet TDT): text for each finished phrase.
    Transducer,
}

#[derive(Debug)]
pub struct ModelSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub kind: ModelKind,
    pub files: &'static [ModelFile],
    /// Encoder, decoder, joiner (empty for Whisper), tokens: names from `files`.
    pub parts: [&'static str; 4],
    /// A streaming model that gives the live text and instant commands while this one writes
    /// each phrase's final text. It is downloaded along with this one.
    pub live: Option<&'static str>,
    /// Offered first when voice is set up.
    pub recommended: bool,
    /// The user picks a language (Whisper); the others know theirs or detect it.
    pub languages: bool,
}

macro_rules! hf {
    ($repo:literal, $rev:literal, $file:literal) => {
        concat!("https://huggingface.co/csukuangfj/", $repo, "/resolve/", $rev, "/", $file)
    };
}

pub const MODELS: &[ModelSpec] = &[
    ModelSpec {
        id: "en-accurate",
        label: "English · accurate",
        description: "NVIDIA Parakeet: far fewer mistakes with accents, casual speech and noise. Text still appears while you speak and instant commands react at once; each phrase is re-read when you pause.",
        kind: ModelKind::Transducer,
        files: &[
            ModelFile {
                name: "parakeet-encoder.int8.onnx",
                url: hf!("sherpa-onnx-nemo-parakeet-tdt-0.6b-v2-int8", "84b478d541cdbf0c296a7ab5f1e20a6f8f998114", "encoder.int8.onnx"),
                sha256: "92a10bd9c23936ea0566c29f963bc57c2a5df4261b6a8921c39abea66557ca8b",
                size: 652_282_309,
            },
            ModelFile {
                name: "parakeet-decoder.int8.onnx",
                url: hf!("sherpa-onnx-nemo-parakeet-tdt-0.6b-v2-int8", "84b478d541cdbf0c296a7ab5f1e20a6f8f998114", "decoder.int8.onnx"),
                sha256: "4d097bae3bac5c96018d5293ba39f1b657296102b142affda40378f38b020f41",
                size: 7_257_753,
            },
            ModelFile {
                name: "parakeet-joiner.int8.onnx",
                url: hf!("sherpa-onnx-nemo-parakeet-tdt-0.6b-v2-int8", "84b478d541cdbf0c296a7ab5f1e20a6f8f998114", "joiner.int8.onnx"),
                sha256: "77a29f3e5ac7d37074e0af465391b80f314015d5b97f0f90c6c7767f1d56f428",
                size: 1_739_080,
            },
            ModelFile {
                name: "parakeet-tokens.txt",
                url: hf!("sherpa-onnx-nemo-parakeet-tdt-0.6b-v2-int8", "84b478d541cdbf0c296a7ab5f1e20a6f8f998114", "tokens.txt"),
                sha256: "ec182b70dd42113aff6c5372c75cac58c952443eb22322f57bbd7f53977d497d",
                size: 9_384,
            },
        ],
        parts: ["parakeet-encoder.int8.onnx", "parakeet-decoder.int8.onnx", "parakeet-joiner.int8.onnx", "parakeet-tokens.txt"],
        live: Some("en"),
        recommended: true,
        languages: false,
    },
    ModelSpec {
        id: "en",
        label: "English · fast",
        description: "Small and quick to download. Text appears while you speak and instant commands react at once, but it often mishears accents, casual speech and noisy rooms.",
        kind: ModelKind::Streaming,
        files: &[
            ModelFile {
                name: "encoder.int8.onnx",
                url: hf!("sherpa-onnx-streaming-zipformer-en-2023-06-26", "672fbf1b30579d6585301139bb363f42a0ad4a24", "encoder-epoch-99-avg-1-chunk-16-left-128.int8.onnx"),
                sha256: "563fde436d16cf7607cf408cd6b30909819d03162652ef389c2450ced3f45ac1",
                size: 71_083_163,
            },
            ModelFile {
                name: "decoder.int8.onnx",
                url: hf!("sherpa-onnx-streaming-zipformer-en-2023-06-26", "672fbf1b30579d6585301139bb363f42a0ad4a24", "decoder-epoch-99-avg-1-chunk-16-left-128.int8.onnx"),
                sha256: "98da299f471e38bb4e1a8df579b8cc9122d6039576a77e357b3c60f17dd83b02",
                size: 1_307_236,
            },
            ModelFile {
                name: "joiner.int8.onnx",
                url: hf!("sherpa-onnx-streaming-zipformer-en-2023-06-26", "672fbf1b30579d6585301139bb363f42a0ad4a24", "joiner-epoch-99-avg-1-chunk-16-left-128.int8.onnx"),
                sha256: "d944208d660d67c8d72cd2acaeac971fa5ceb8c80e76c1968148846fedd6e297",
                size: 259_335,
            },
            ModelFile {
                name: "tokens.txt",
                url: hf!("sherpa-onnx-streaming-zipformer-en-2023-06-26", "672fbf1b30579d6585301139bb363f42a0ad4a24", "tokens.txt"),
                sha256: "49e3c2646595fd907228b3c6787069658f67b17377c60aeb8619c4551b2316fb",
                size: 5_048,
            },
        ],
        parts: ["encoder.int8.onnx", "decoder.int8.onnx", "joiner.int8.onnx", "tokens.txt"],
        live: None,
        recommended: false,
        languages: false,
    },
    ModelSpec {
        id: "eu",
        label: "European languages · accurate",
        description: "NVIDIA Parakeet v3: 25 European languages, detected as you speak. Text arrives after each pause, not while you speak.",
        kind: ModelKind::Transducer,
        files: &[
            ModelFile {
                name: "parakeet3-encoder.int8.onnx",
                url: hf!("sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8", "47ae16ffe8296c615b38407145d645adf5f9e8c0", "encoder.int8.onnx"),
                sha256: "269c3819b33395c9a85b68afa6378d76cb52ccb2f38cb9e657285c23e0a1ebe8",
                size: 653_312_901,
            },
            ModelFile {
                name: "parakeet3-decoder.int8.onnx",
                url: hf!("sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8", "47ae16ffe8296c615b38407145d645adf5f9e8c0", "decoder.int8.onnx"),
                sha256: "0222a86147299d4dee90edf95b6d13827edb42ad8b7c9cf0b2582f030937c0b5",
                size: 11_845_274,
            },
            ModelFile {
                name: "parakeet3-joiner.int8.onnx",
                url: hf!("sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8", "47ae16ffe8296c615b38407145d645adf5f9e8c0", "joiner.int8.onnx"),
                sha256: "cbd02f3696e9944970111fb439d9c3fd365a80374565f13f2b9c7007d253fc98",
                size: 6_355_277,
            },
            ModelFile {
                name: "parakeet3-tokens.txt",
                url: hf!("sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8", "47ae16ffe8296c615b38407145d645adf5f9e8c0", "tokens.txt"),
                sha256: "d58544679ea4bc6ac563d1f545eb7d474bd6cfa467f0a6e2c1dc1c7d37e3c35d",
                size: 93_939,
            },
        ],
        parts: ["parakeet3-encoder.int8.onnx", "parakeet3-decoder.int8.onnx", "parakeet3-joiner.int8.onnx", "parakeet3-tokens.txt"],
        live: None,
        recommended: false,
        languages: false,
    },
    ModelSpec {
        id: "multi",
        label: "Multilingual",
        description: "Whisper base, 99 languages. Text arrives after each pause, not while you speak.",
        kind: ModelKind::Whisper,
        files: &[
            ModelFile {
                name: "base-encoder.int8.onnx",
                url: hf!("sherpa-onnx-whisper-base", "bb53ee204431c90d314c1cc08d28d23e5b7927cc", "base-encoder.int8.onnx"),
                sha256: "0b8fb1304b6109976038efff5ace81720e00386f3ff6b54ee8c75291ca0a1e11",
                size: 29_120_534,
            },
            ModelFile {
                name: "base-decoder.int8.onnx",
                url: hf!("sherpa-onnx-whisper-base", "bb53ee204431c90d314c1cc08d28d23e5b7927cc", "base-decoder.int8.onnx"),
                sha256: "9759d217388a01b3a4c7c15533201067b48ae819c4daafc8624e64b9409dc02d",
                size: 130_672_026,
            },
            ModelFile {
                name: "base-tokens.txt",
                url: hf!("sherpa-onnx-whisper-base", "bb53ee204431c90d314c1cc08d28d23e5b7927cc", "base-tokens.txt"),
                sha256: "b34b360dbb493e781e479794586d661700670d65564001f23024971d1f2fa126",
                size: 816_730,
            },
        ],
        parts: ["base-encoder.int8.onnx", "base-decoder.int8.onnx", "", "base-tokens.txt"],
        live: None,
        recommended: false,
        languages: true,
    },
];

/// The model used when none was chosen: the accurate English one once it is downloaded, else
/// the small one (so voice keeps working for people who have only that).
pub fn default_model(data_dir: &Path) -> &'static str {
    if model_ready(data_dir, "en-accurate") || !model_ready(data_dir, "en") {
        "en-accurate"
    } else {
        "en"
    }
}

pub fn model_spec(id: &str) -> Option<&'static ModelSpec> {
    MODELS.iter().find(|m| m.id == id)
}

/// Languages offered with the multilingual model (Whisper codes); "" detects the language.
pub const LANGUAGES: &[(&str, &str)] = &[
    ("", "Detect automatically"),
    ("en", "English"),
    ("de", "Deutsch"),
    ("es", "Español"),
    ("fr", "Français"),
    ("it", "Italiano"),
    ("pt", "Português"),
    ("nl", "Nederlands"),
    ("pl", "Polski"),
    ("ru", "Русский"),
    ("uk", "Українська"),
    ("tr", "Türkçe"),
    ("ja", "日本語"),
    ("ko", "한국어"),
    ("zh", "中文"),
    ("ar", "العربية"),
    ("hi", "हिन्दी"),
];

// =============================================================================================
// Install, verify, delete
// =============================================================================================

pub fn voice_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("voice")
}

pub fn engine_dir(data_dir: &Path) -> PathBuf {
    voice_dir(data_dir).join(format!("engine-{ENGINE_VERSION}"))
}

pub fn model_dir(data_dir: &Path, id: &str) -> PathBuf {
    voice_dir(data_dir).join("models").join(id)
}

const MARKER: &str = ".verified";

/// Lowercase hex SHA-256 of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Whether a file has the expected size and SHA-256.
pub fn verify_file(path: &Path, sha256: &str, size: u64) -> Result<(), String> {
    use std::io::Read;
    let meta = std::fs::metadata(path).map_err(|err| format!("{}: {err}", path.display()))?;
    if meta.len() != size {
        return Err(format!("{} has {} bytes, expected {size}", path.display(), meta.len()));
    }
    let mut file = std::fs::File::open(path).map_err(|err| err.to_string())?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = file.read(&mut buf).map_err(|err| err.to_string())?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let got = hex(&hasher.finalize());
    if !got.eq_ignore_ascii_case(sha256) {
        return Err(format!("{} failed its checksum (got {got}, expected {sha256})", path.display()));
    }
    Ok(())
}

pub fn engine_installed(data_dir: &Path) -> bool {
    let Some(asset) = engine_asset() else { return false };
    let dir = engine_dir(data_dir);
    dir.join(MARKER).is_file() && asset.libs.iter().all(|lib| dir.join(lib).is_file())
}

pub fn model_installed(data_dir: &Path, id: &str) -> bool {
    let Some(spec) = model_spec(id) else { return false };
    let dir = model_dir(data_dir, id);
    // Sizes are checked here; checksums were checked when the files arrived (and the marker
    // was written only then).
    dir.join(MARKER).is_file()
        && spec
            .files
            .iter()
            .all(|f| std::fs::metadata(dir.join(f.name)).map(|m| m.len() == f.size).unwrap_or(false))
}

/// The model and the live model it works with (if any) are downloaded.
pub fn model_ready(data_dir: &Path, id: &str) -> bool {
    let Some(spec) = model_spec(id) else { return false };
    model_installed(data_dir, id) && spec.live.is_none_or(|live| model_installed(data_dir, live))
}

/// The models `id` needs: itself, then its live model.
fn needed(id: &str) -> Vec<&'static ModelSpec> {
    let Some(spec) = model_spec(id) else { return Vec::new() };
    let mut out = vec![spec];
    if let Some(live) = spec.live.and_then(model_spec) {
        out.push(live);
    }
    out
}

/// Bytes still to download before `id` works: the engine (if missing), the model and its live
/// model.
pub fn download_size(data_dir: &Path, id: &str) -> u64 {
    let engine = if engine_installed(data_dir) { 0 } else { engine_asset().map(|a| a.size).unwrap_or(0) };
    let models: u64 = needed(id).iter().filter(|m| !model_installed(data_dir, m.id)).map(|m| model_size(m.id)).sum();
    engine + models
}

/// The model's own files (without its live model).
pub fn model_size(id: &str) -> u64 {
    model_spec(id).map(|m| m.files.iter().map(|f| f.size).sum()).unwrap_or(0)
}

/// Download `url` to `dest`, hashing as it streams. The file appears only when its size and
/// SHA-256 match; anything else leaves no file behind.
pub async fn download_verified(
    client: &reqwest::Client,
    url: &str,
    dest: &Path,
    sha256: &str,
    size: u64,
    cancel: &CancellationToken,
    progress: &(dyn Fn(u64) + Send + Sync),
) -> Result<(), String> {
    use futures_util::StreamExt;
    use tokio::io::AsyncWriteExt;
    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent).await.map_err(|err| err.to_string())?;
    }
    let part = dest.with_extension("part");
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|err| format!("could not download {url}: {err}"))?;
    if !response.status().is_success() {
        return Err(format!("could not download {url}: HTTP {}", response.status()));
    }
    let mut file = tokio::fs::File::create(&part).await.map_err(|err| err.to_string())?;
    let mut hasher = Sha256::new();
    let mut got: u64 = 0;
    let mut stream = response.bytes_stream();
    let result: Result<(), String> = async {
        loop {
            let chunk = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err("download cancelled".to_string()),
                chunk = stream.next() => chunk,
            };
            let Some(chunk) = chunk else { break };
            let chunk = chunk.map_err(|err| format!("download interrupted: {err}"))?;
            got += chunk.len() as u64;
            if got > size {
                return Err(format!("{url} is larger than expected ({size} bytes)"));
            }
            hasher.update(&chunk);
            file.write_all(&chunk).await.map_err(|err| err.to_string())?;
            progress(chunk.len() as u64);
        }
        file.flush().await.map_err(|err| err.to_string())?;
        if got != size {
            return Err(format!("{url} has {got} bytes, expected {size}"));
        }
        let digest = hex(&hasher.finalize_reset());
        if !digest.eq_ignore_ascii_case(sha256) {
            return Err(format!("{url} failed its checksum (got {digest}, expected {sha256})"));
        }
        Ok(())
    }
    .await;
    drop(file);
    match result {
        Ok(()) => {
            let _ = tokio::fs::remove_file(dest).await;
            tokio::fs::rename(&part, dest).await.map_err(|err| err.to_string())
        }
        Err(err) => {
            let _ = tokio::fs::remove_file(&part).await;
            Err(err)
        }
    }
}

/// Take the listed libraries out of a sherpa-onnx `.tar.bz2` release archive.
pub fn extract_libs(archive: &Path, dest: &Path, libs: &[&str]) -> Result<(), String> {
    std::fs::create_dir_all(dest).map_err(|err| err.to_string())?;
    let file = std::fs::File::open(archive).map_err(|err| err.to_string())?;
    let mut tar = tar::Archive::new(bzip2::read::BzDecoder::new(std::io::BufReader::new(file)));
    let mut found = Vec::new();
    for entry in tar.entries().map_err(|err| format!("bad engine archive: {err}"))? {
        let mut entry = entry.map_err(|err| format!("bad engine archive: {err}"))?;
        let path = entry.path().map_err(|err| err.to_string())?.into_owned();
        let Some(name) = path.file_name().and_then(|n| n.to_str()).map(str::to_string) else { continue };
        let in_lib = path.parent().and_then(|p| p.file_name()).map(|p| p == "lib").unwrap_or(false);
        if !in_lib || !libs.contains(&name.as_str()) || !entry.header().entry_type().is_file() {
            continue;
        }
        let target = dest.join(&name);
        let tmp = dest.join(format!("{name}.part"));
        let mut out = std::fs::File::create(&tmp).map_err(|err| err.to_string())?;
        std::io::copy(&mut entry, &mut out).map_err(|err| err.to_string())?;
        drop(out);
        let _ = std::fs::remove_file(&target);
        std::fs::rename(&tmp, &target).map_err(|err| err.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755));
        }
        found.push(name);
    }
    for lib in libs {
        if !found.iter().any(|f| f == lib) {
            return Err(format!("the engine archive has no {lib}"));
        }
    }
    Ok(())
}

/// Download (only what is missing) and verify the engine and model `id`.
pub async fn install(
    data_dir: &Path,
    id: &str,
    cancel: &CancellationToken,
    progress: Arc<dyn Fn(u64, u64) + Send + Sync>,
) -> Result<(), String> {
    model_spec(id).ok_or_else(|| format!("unknown voice model \"{id}\""))?;
    let asset = engine_asset().ok_or("voice control has no speech engine for this kind of computer")?;
    let total = download_size(data_dir, id);
    let done = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let tick = {
        let done = done.clone();
        let progress = progress.clone();
        move |n: u64| {
            let now = done.fetch_add(n, Ordering::Relaxed) + n;
            progress(now, total);
        }
    };
    let client = reqwest::Client::builder()
        .user_agent(concat!("serika-code/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(20))
        .build()
        .map_err(|err| err.to_string())?;
    if !engine_installed(data_dir) {
        let dir = engine_dir(data_dir);
        let archive = voice_dir(data_dir).join("engine.tar.bz2");
        download_verified(&client, asset.url, &archive, asset.sha256, asset.size, cancel, &tick).await?;
        let libs = asset.libs.to_vec();
        let (a, d) = (archive.clone(), dir.clone());
        let extracted = tokio::task::spawn_blocking(move || extract_libs(&a, &d, &libs))
            .await
            .map_err(|err| err.to_string())?;
        let _ = std::fs::remove_file(&archive);
        extracted?;
        std::fs::write(dir.join(MARKER), asset.sha256).map_err(|err| err.to_string())?;
    }
    // The small live model first: it is quick, and voice works with it alone.
    for spec in needed(id).into_iter().rev() {
        if model_installed(data_dir, spec.id) {
            continue;
        }
        let dir = model_dir(data_dir, spec.id);
        let _ = std::fs::remove_file(dir.join(MARKER));
        for file in spec.files {
            let dest = dir.join(file.name);
            if verify_file(&dest, file.sha256, file.size).is_ok() {
                tick(file.size);
                continue;
            }
            download_verified(&client, file.url, &dest, file.sha256, file.size, cancel, &tick).await?;
        }
        std::fs::write(dir.join(MARKER), "ok").map_err(|err| err.to_string())?;
    }
    progress(total, total);
    Ok(())
}

/// Delete "all", "engine" or one model's files.
pub fn remove(data_dir: &Path, what: &str) -> Result<(), String> {
    let path = match what {
        "all" => voice_dir(data_dir),
        "engine" => engine_dir(data_dir),
        id if model_spec(id).is_some() => model_dir(data_dir, id),
        other => return Err(format!("unknown voice download \"{other}\"")),
    };
    if path.exists() {
        std::fs::remove_dir_all(&path).map_err(|err| format!("could not delete {}: {err}", path.display()))?;
    }
    Ok(())
}

// =============================================================================================
// The engine: sherpa-onnx's C API, loaded at run time
// =============================================================================================

type P = *const c_char;

#[repr(C)]
#[derive(Clone, Copy)]
struct FeatureConfig {
    sample_rate: i32,
    feature_dim: i32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct Three {
    a: P,
    b: P,
    c: P,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct Two {
    a: P,
    b: P,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct One {
    a: P,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct PtrInt {
    p: P,
    n: i32,
}

/// `SherpaOnnxOnlineModelConfig` (sherpa-onnx 2.0.4 c-api.h).
#[repr(C)]
struct OnlineModelConfig {
    transducer: Three,
    paraformer: Two,
    zipformer2_ctc: One,
    tokens: P,
    num_threads: i32,
    provider: P,
    debug: i32,
    model_type: P,
    modeling_unit: P,
    bpe_vocab: P,
    tokens_buf: P,
    tokens_buf_size: i32,
    nemo_ctc: One,
    t_one_ctc: One,
    kaldi: One,
}

/// `SherpaOnnxOnlineRecognizerConfig` (sherpa-onnx 2.0.4 c-api.h).
#[repr(C)]
struct OnlineRecognizerConfig {
    feat: FeatureConfig,
    model: OnlineModelConfig,
    decoding_method: P,
    max_active_paths: i32,
    enable_endpoint: i32,
    rule1_min_trailing_silence: f32,
    rule2_min_trailing_silence: f32,
    rule3_min_utterance_length: f32,
    hotwords_file: P,
    hotwords_score: f32,
    ctc_fst_decoder: PtrInt,
    rule_fsts: P,
    rule_fars: P,
    blank_penalty: f32,
    hotwords_buf: P,
    hotwords_buf_size: i32,
    hr: Three,
}

/// `SherpaOnnxOfflineWhisperModelConfig`.
#[repr(C)]
struct OfflineWhisper {
    encoder: P,
    decoder: P,
    language: P,
    task: P,
    tail_paddings: i32,
    enable_token_timestamps: i32,
    enable_segment_timestamps: i32,
}

/// `SherpaOnnxOfflineSenseVoiceModelConfig`.
#[repr(C)]
struct OfflineSenseVoice {
    model: P,
    language: P,
    use_itn: i32,
}

/// `SherpaOnnxOfflineMoonshineModelConfig`.
#[repr(C)]
struct OfflineMoonshine {
    preprocessor: P,
    encoder: P,
    uncached_decoder: P,
    cached_decoder: P,
    merged_decoder: P,
}

/// `SherpaOnnxOfflineCanaryModelConfig`.
#[repr(C)]
struct OfflineCanary {
    encoder: P,
    decoder: P,
    src_lang: P,
    tgt_lang: P,
    use_pnc: i32,
}

/// `SherpaOnnxOfflineFunASRNanoModelConfig`.
#[repr(C)]
struct OfflineFunAsrNano {
    encoder_adaptor: P,
    llm: P,
    embedding: P,
    tokenizer: P,
    system_prompt: P,
    user_prompt: P,
    max_new_tokens: i32,
    temperature: f32,
    top_p: f32,
    seed: i32,
    language: P,
    itn: i32,
    hotwords: P,
}

/// `SherpaOnnxOfflineQwen3ASRModelConfig`.
#[repr(C)]
struct OfflineQwen3Asr {
    conv_frontend: P,
    encoder: P,
    decoder: P,
    tokenizer: P,
    max_total_len: i32,
    max_new_tokens: i32,
    temperature: f32,
    top_p: f32,
    seed: i32,
    hotwords: P,
}

/// `SherpaOnnxOfflineCohereTranscribeModelConfig`.
#[repr(C)]
struct OfflineCohere {
    encoder: P,
    decoder: P,
    language: P,
    use_punct: i32,
    use_itn: i32,
}

/// `SherpaOnnxOfflineModelConfig` (sherpa-onnx 2.0.4 c-api.h), field for field. Only one model
/// family is filled in; everything else stays zero, which the library reads as "not used".
#[repr(C)]
struct OfflineModelConfig {
    transducer: Three,
    paraformer: One,
    nemo_ctc: One,
    whisper: OfflineWhisper,
    tdnn: One,
    tokens: P,
    num_threads: i32,
    debug: i32,
    provider: P,
    model_type: P,
    modeling_unit: P,
    bpe_vocab: P,
    telespeech_ctc: P,
    sense_voice: OfflineSenseVoice,
    moonshine: OfflineMoonshine,
    fire_red_asr: Two,
    dolphin: One,
    zipformer_ctc: One,
    canary: OfflineCanary,
    wenet_ctc: One,
    omnilingual: One,
    medasr: One,
    funasr_nano: OfflineFunAsrNano,
    fire_red_asr_ctc: One,
    qwen3_asr: OfflineQwen3Asr,
    cohere_transcribe: OfflineCohere,
    w2v_bert_ctc: One,
    kaldi: One,
}

/// `SherpaOnnxOfflineLMConfig`.
#[repr(C)]
struct OfflineLm {
    model: P,
    scale: f32,
}

/// `SherpaOnnxOfflineRecognizerConfig` (sherpa-onnx 2.0.4 c-api.h), field for field. Zeroed
/// fields are the library's defaults. The layout test below checks sizes and offsets against
/// the C header.
#[repr(C)]
struct OfflineRecognizerConfig {
    feat: FeatureConfig,
    model: OfflineModelConfig,
    lm: OfflineLm,
    decoding_method: P,
    max_active_paths: i32,
    hotwords_file: P,
    hotwords_score: f32,
    rule_fsts: P,
    rule_fars: P,
    blank_penalty: f32,
    hr: Three,
    ctc_fst_decoder: PtrInt,
}

/// The first field of `SherpaOnnxOnlineRecognizerResult`.
#[repr(C)]
struct OnlineResult {
    text: P,
}

type Handle = *const c_void;

struct Api {
    version: unsafe extern "C" fn() -> P,
    online_create: unsafe extern "C" fn(*const OnlineRecognizerConfig) -> Handle,
    online_destroy: unsafe extern "C" fn(Handle),
    online_stream: unsafe extern "C" fn(Handle) -> Handle,
    online_stream_destroy: unsafe extern "C" fn(Handle),
    online_accept: unsafe extern "C" fn(Handle, i32, *const f32, i32),
    online_ready: unsafe extern "C" fn(Handle, Handle) -> i32,
    online_decode: unsafe extern "C" fn(Handle, Handle),
    online_result: unsafe extern "C" fn(Handle, Handle) -> *const OnlineResult,
    online_result_destroy: unsafe extern "C" fn(*const OnlineResult),
    online_reset: unsafe extern "C" fn(Handle, Handle),
    online_endpoint: unsafe extern "C" fn(Handle, Handle) -> i32,
    offline_create: unsafe extern "C" fn(*const OfflineRecognizerConfig) -> Handle,
    offline_destroy: unsafe extern "C" fn(Handle),
    offline_stream: unsafe extern "C" fn(Handle) -> Handle,
    offline_stream_destroy: unsafe extern "C" fn(Handle),
    offline_accept: unsafe extern "C" fn(Handle, i32, *const f32, i32),
    offline_decode: unsafe extern "C" fn(Handle, Handle),
    offline_json: unsafe extern "C" fn(Handle) -> P,
    offline_json_free: unsafe extern "C" fn(P),
    // Kept last: the functions above point into these.
    _libs: Vec<libloading::Library>,
}

// SAFETY: the API is a table of plain C functions; the libraries stay loaded while it lives.
unsafe impl Send for Api {}
unsafe impl Sync for Api {}

fn open_library(path: &Path) -> Result<libloading::Library, String> {
    #[cfg(windows)]
    {
        // LOAD_WITH_ALTERED_SEARCH_PATH: the DLL's own folder is searched for what it needs.
        // SAFETY: loading a library we downloaded and verified; its initialisers run here.
        unsafe { libloading::os::windows::Library::load_with_flags(path, 0x0000_0008) }
            .map(Into::into)
            .map_err(|err| format!("could not load {}: {err}", path.display()))
    }
    #[cfg(not(windows))]
    {
        // SAFETY: as above.
        unsafe { libloading::Library::new(path) }.map_err(|err| format!("could not load {}: {err}", path.display()))
    }
}

impl Api {
    fn load(dir: &Path) -> Result<Self, String> {
        let asset = engine_asset().ok_or("no speech engine for this computer")?;
        let runtime = open_library(&dir.join(asset.runtime_lib))?;
        let engine = open_library(&dir.join(asset.engine_lib))?;
        macro_rules! sym {
            ($name:literal) => {
                // SAFETY: the signature matches sherpa-onnx 2.0.4's c-api.h.
                *unsafe { engine.get(concat!($name, "\0").as_bytes()) }
                    .map_err(|err| format!("the speech engine has no {}: {err}", $name))?
            };
        }
        Ok(Self {
            version: sym!("SherpaOnnxGetVersionStr"),
            online_create: sym!("SherpaOnnxCreateOnlineRecognizer"),
            online_destroy: sym!("SherpaOnnxDestroyOnlineRecognizer"),
            online_stream: sym!("SherpaOnnxCreateOnlineStream"),
            online_stream_destroy: sym!("SherpaOnnxDestroyOnlineStream"),
            online_accept: sym!("SherpaOnnxOnlineStreamAcceptWaveform"),
            online_ready: sym!("SherpaOnnxIsOnlineStreamReady"),
            online_decode: sym!("SherpaOnnxDecodeOnlineStream"),
            online_result: sym!("SherpaOnnxGetOnlineStreamResult"),
            online_result_destroy: sym!("SherpaOnnxDestroyOnlineRecognizerResult"),
            online_reset: sym!("SherpaOnnxOnlineStreamReset"),
            online_endpoint: sym!("SherpaOnnxOnlineStreamIsEndpoint"),
            offline_create: sym!("SherpaOnnxCreateOfflineRecognizer"),
            offline_destroy: sym!("SherpaOnnxDestroyOfflineRecognizer"),
            offline_stream: sym!("SherpaOnnxCreateOfflineStream"),
            offline_stream_destroy: sym!("SherpaOnnxDestroyOfflineStream"),
            offline_accept: sym!("SherpaOnnxAcceptWaveformOffline"),
            offline_decode: sym!("SherpaOnnxDecodeOfflineStream"),
            offline_json: sym!("SherpaOnnxGetOfflineStreamResultAsJson"),
            offline_json_free: sym!("SherpaOnnxDestroyOfflineStreamResultJson"),
            _libs: vec![engine, runtime],
        })
    }

    fn version(&self) -> String {
        // SAFETY: returns a static NUL-terminated string.
        unsafe { cstr((self.version)()) }
    }
}

/// Copy a C string (NULL becomes "").
unsafe fn cstr(p: P) -> String {
    if p.is_null() {
        String::new()
    } else {
        CStr::from_ptr(p).to_string_lossy().into_owned()
    }
}

fn path_c(path: &Path) -> Result<CString, String> {
    CString::new(path.to_string_lossy().as_bytes()).map_err(|_| format!("bad path {}", path.display()))
}

fn threads() -> i32 {
    std::thread::available_parallelism().map(|n| (n.get() / 2).clamp(1, 4) as i32).unwrap_or(2)
}

/// Threads for an offline model (Whisper, Parakeet): SERIKA_VOICE_THREADS overrides it, for
/// tuning.
fn offline_threads() -> i32 {
    std::env::var("SERIKA_VOICE_THREADS").ok().and_then(|v| v.parse().ok()).map(|n: i32| n.clamp(1, 16)).unwrap_or_else(threads)
}

/// Text of `audio` from an offline recognizer.
fn offline_text(api: &Api, rec: Handle, audio: &[f32]) -> String {
    // SAFETY: valid handles; the stream is destroyed before returning.
    let text = unsafe {
        let stream = (api.offline_stream)(rec);
        if stream.is_null() {
            return String::new();
        }
        (api.offline_accept)(stream, SAMPLE_RATE as i32, audio.as_ptr(), audio.len() as i32);
        (api.offline_decode)(rec, stream);
        let json = (api.offline_json)(stream);
        let raw = cstr(json);
        if !json.is_null() {
            (api.offline_json_free)(json);
        }
        (api.offline_stream_destroy)(stream);
        serde_json::from_str::<Value>(&raw)
            .ok()
            .and_then(|v| v.get("text").and_then(Value::as_str).map(str::to_string))
            .unwrap_or_default()
    };
    text.trim().to_string()
}

/// Where a model's files are.
#[derive(Debug, Clone)]
pub struct ModelPaths {
    pub kind: ModelKind,
    pub encoder: PathBuf,
    pub decoder: PathBuf,
    pub joiner: Option<PathBuf>,
    pub tokens: PathBuf,
}

impl ModelPaths {
    pub fn installed(data_dir: &Path, spec: &ModelSpec) -> Self {
        let dir = model_dir(data_dir, spec.id);
        Self {
            kind: spec.kind,
            encoder: dir.join(spec.parts[0]),
            decoder: dir.join(spec.parts[1]),
            joiner: (!spec.parts[2].is_empty()).then(|| dir.join(spec.parts[2])),
            tokens: dir.join(spec.parts[3]),
        }
    }

    /// Any sherpa-onnx streaming transducer or Whisper model in a folder (for trying other
    /// models from the command line): encoder*, decoder*, joiner* and *tokens.txt, preferring
    /// int8 files. With `offline`, a transducer is a non-streaming NeMo one (Parakeet).
    pub fn guess(dir: &Path, offline: bool) -> Result<Self, String> {
        let names: Vec<String> = std::fs::read_dir(dir)
            .map_err(|err| format!("{}: {err}", dir.display()))?
            .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
            .collect();
        let pick = |part: &str| -> Option<PathBuf> {
            let mut found: Vec<&String> = names.iter().filter(|n| n.contains(part) && n.ends_with(".onnx")).collect();
            found.sort_by_key(|n| (!n.contains("int8"), n.len()));
            found.first().map(|n| dir.join(n))
        };
        let tokens = names.iter().find(|n| n.ends_with("tokens.txt")).map(|n| dir.join(n)).ok_or("no tokens.txt in the folder")?;
        let encoder = pick("encoder").ok_or("no encoder*.onnx in the folder")?;
        let decoder = pick("decoder").ok_or("no decoder*.onnx in the folder")?;
        let joiner = pick("joiner");
        let kind = match (joiner.is_some(), offline) {
            (true, false) => ModelKind::Streaming,
            (true, true) => ModelKind::Transducer,
            (false, _) => ModelKind::Whisper,
        };
        Ok(Self { kind, encoder, decoder, joiner, tokens })
    }
}

/// A loaded recognizer of either kind. Streams come from it per listening session.
enum Model {
    Online { api: Arc<Api>, handle: Handle },
    Offline { api: Arc<Api>, handle: Handle },
}

// SAFETY: sherpa-onnx recognizers can be used from any thread; each stream from one at a time.
unsafe impl Send for Model {}
unsafe impl Sync for Model {}

impl Drop for Model {
    fn drop(&mut self) {
        // SAFETY: the handle came from the matching create call and is destroyed once.
        unsafe {
            match self {
                Model::Online { api, handle } => (api.online_destroy)(*handle),
                Model::Offline { api, handle } => (api.offline_destroy)(*handle),
            }
        }
    }
}

impl Model {
    fn load(api: Arc<Api>, paths: &ModelPaths, language: &str, end_silence: f32) -> Result<Self, String> {
        match paths.kind {
            ModelKind::Streaming => {
                let joiner = paths.joiner.as_ref().ok_or("a streaming model needs a joiner")?;
                let (enc, dec, join, tokens) = (path_c(&paths.encoder)?, path_c(&paths.decoder)?, path_c(joiner)?, path_c(&paths.tokens)?);
                let provider = CString::new("cpu").unwrap();
                let method = CString::new("greedy_search").unwrap();
                // SAFETY: all-zero is the documented starting point for this struct.
                let mut config: Box<OnlineRecognizerConfig> = Box::new(unsafe { std::mem::zeroed() });
                config.feat = FeatureConfig { sample_rate: SAMPLE_RATE as i32, feature_dim: 80 };
                config.model.transducer = Three { a: enc.as_ptr(), b: dec.as_ptr(), c: join.as_ptr() };
                config.model.tokens = tokens.as_ptr();
                config.model.num_threads = threads().min(2);
                config.model.provider = provider.as_ptr();
                config.decoding_method = method.as_ptr();
                config.max_active_paths = 4;
                config.enable_endpoint = 1;
                config.rule1_min_trailing_silence = 2.4;
                config.rule2_min_trailing_silence = end_silence.max(0.3) + 0.4;
                config.rule3_min_utterance_length = 20.0;
                // SAFETY: the config and the strings it points to outlive the call; the library
                // copies what it keeps.
                let handle = unsafe { (api.online_create)(&*config) };
                if handle.is_null() {
                    return Err("the speech engine could not open the model (see the log)".into());
                }
                Ok(Model::Online { api, handle })
            }
            ModelKind::Whisper | ModelKind::Transducer => {
                let (enc, dec, tokens) = (path_c(&paths.encoder)?, path_c(&paths.decoder)?, path_c(&paths.tokens)?);
                let provider = CString::new("cpu").unwrap();
                let method = CString::new("greedy_search").unwrap();
                let language = CString::new(language).map_err(|_| "bad language")?;
                let task = CString::new("transcribe").unwrap();
                let nemo = CString::new("nemo_transducer").unwrap();
                let joiner = match &paths.joiner {
                    Some(j) => Some(path_c(j)?),
                    None => None,
                };
                // SAFETY: as above.
                let mut config: Box<OfflineRecognizerConfig> = Box::new(unsafe { std::mem::zeroed() });
                // Parakeet reads its own feature size (128) from the model; 80 is Whisper's.
                config.feat = FeatureConfig { sample_rate: SAMPLE_RATE as i32, feature_dim: 80 };
                if paths.kind == ModelKind::Whisper {
                    config.model.whisper = OfflineWhisper {
                        encoder: enc.as_ptr(),
                        decoder: dec.as_ptr(),
                        language: language.as_ptr(),
                        task: task.as_ptr(),
                        tail_paddings: -1,
                        enable_token_timestamps: 0,
                        enable_segment_timestamps: 0,
                    };
                } else {
                    let joiner = joiner.as_ref().ok_or("a transducer model needs a joiner")?;
                    config.model.transducer = Three { a: enc.as_ptr(), b: dec.as_ptr(), c: joiner.as_ptr() };
                    config.model.model_type = nemo.as_ptr();
                }
                config.model.tokens = tokens.as_ptr();
                config.model.num_threads = offline_threads();
                config.model.provider = provider.as_ptr();
                config.decoding_method = method.as_ptr();
                // SAFETY: as above.
                let handle = unsafe { (api.offline_create)(&*config) };
                if handle.is_null() {
                    return Err("the speech engine could not open the model (see the log)".into());
                }
                Ok(Model::Offline { api, handle })
            }
        }
    }

    /// Decode one finished phrase with an offline model ("" for a streaming one).
    fn transcribe(&self, audio: &[f32]) -> String {
        let Model::Offline { api, handle } = self else { return String::new() };
        offline_text(api, *handle, audio)
    }

    fn decoder(self: &Arc<Self>) -> Box<dyn Decoder> {
        match &**self {
            Model::Online { api, handle } => {
                // SAFETY: valid recognizer handle.
                let stream = unsafe { (api.online_stream)(*handle) };
                Box::new(OnlineDecoder { model: self.clone(), api: api.clone(), rec: *handle, stream, last: String::new() })
            }
            Model::Offline { api, handle } => Box::new(PhraseDecoder {
                _model: self.clone(),
                api: api.clone(),
                rec: *handle,
                audio: Vec::new(),
                decoded_len: 0,
                last: String::new(),
                last_cost: Duration::ZERO,
            }),
        }
    }
}

/// One utterance at a time: audio in, text out.
pub trait Decoder: Send {
    /// 16 kHz mono samples of the current utterance.
    fn accept(&mut self, samples: &[f32]);
    /// The text so far when it changed since the last call.
    fn partial(&mut self) -> Option<String>;
    /// The engine itself thinks the utterance ended.
    fn endpoint(&mut self) -> bool;
    /// Final text of the utterance; the decoder is then ready for the next one. `flush` pads
    /// silence first, for when listening stops in the middle of a word.
    fn finish(&mut self, flush: bool) -> String;
    fn streaming(&self) -> bool;
}

/// Silence padded after the last word when an utterance is cut short, so the engine gives out
/// its final tokens (SERIKA_VOICE_TAIL_MS overrides it, for tuning).
fn tail_ms() -> usize {
    static TAIL: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *TAIL.get_or_init(|| std::env::var("SERIKA_VOICE_TAIL_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(660).clamp(100, 2000))
}

struct OnlineDecoder {
    #[allow(dead_code)]
    model: Arc<Model>,
    api: Arc<Api>,
    rec: Handle,
    stream: Handle,
    last: String,
}

// SAFETY: the stream is used from one thread at a time (the session worker).
unsafe impl Send for OnlineDecoder {}

impl OnlineDecoder {
    fn text(&self) -> String {
        // SAFETY: valid handles; the result is destroyed right after reading its text.
        unsafe {
            let result = (self.api.online_result)(self.rec, self.stream);
            if result.is_null() {
                return String::new();
            }
            let text = cstr((*result).text);
            (self.api.online_result_destroy)(result);
            text
        }
    }
}

impl Decoder for OnlineDecoder {
    fn accept(&mut self, samples: &[f32]) {
        if samples.is_empty() {
            return;
        }
        // SAFETY: valid handles; the slice outlives the call.
        unsafe {
            (self.api.online_accept)(self.stream, SAMPLE_RATE as i32, samples.as_ptr(), samples.len() as i32);
            while (self.api.online_ready)(self.rec, self.stream) != 0 {
                (self.api.online_decode)(self.rec, self.stream);
            }
        }
    }

    fn partial(&mut self) -> Option<String> {
        let text = self.text();
        if text == self.last {
            return None;
        }
        self.last = text.clone();
        Some(text)
    }

    fn endpoint(&mut self) -> bool {
        // SAFETY: valid handles.
        unsafe { (self.api.online_endpoint)(self.rec, self.stream) != 0 }
    }

    fn finish(&mut self, flush: bool) -> String {
        if flush {
            self.accept(&vec![0.0; SAMPLE_RATE as usize * tail_ms() / 1000]);
        }
        let text = self.text();
        // A fresh stream for the next utterance: after silence was padded in, Reset leaves the
        // encoder in a state that misses the start of the next word.
        // SAFETY: valid handles; the old stream is destroyed once and replaced.
        unsafe {
            let fresh = (self.api.online_stream)(self.rec);
            if fresh.is_null() {
                (self.api.online_reset)(self.rec, self.stream);
            } else {
                (self.api.online_stream_destroy)(self.stream);
                self.stream = fresh;
            }
        }
        self.last.clear();
        text
    }

    fn streaming(&self) -> bool {
        true
    }
}

impl Drop for OnlineDecoder {
    fn drop(&mut self) {
        // SAFETY: the stream came from online_stream and is destroyed once.
        unsafe { (self.api.online_stream_destroy)(self.stream) };
    }
}

/// An offline model (Whisper, Parakeet) decodes a whole phrase. While you speak it re-reads the
/// phrase about once a second when that is cheap, so there is still something to show.
struct PhraseDecoder {
    _model: Arc<Model>,
    api: Arc<Api>,
    rec: Handle,
    audio: Vec<f32>,
    decoded_len: usize,
    last: String,
    last_cost: Duration,
}

// SAFETY: as for OnlineDecoder.
unsafe impl Send for PhraseDecoder {}

impl PhraseDecoder {
    fn decode(&mut self) -> String {
        let started = Instant::now();
        // Whisper reads at most 30 s; longer phrases keep their end.
        let max = SAMPLE_RATE as usize * 29;
        let audio = if self.audio.len() > max { &self.audio[self.audio.len() - max..] } else { &self.audio[..] };
        let text = offline_text(&self.api, self.rec, audio);
        self.last_cost = started.elapsed();
        self.decoded_len = self.audio.len();
        text
    }
}

impl Decoder for PhraseDecoder {
    fn accept(&mut self, samples: &[f32]) {
        self.audio.extend_from_slice(samples);
    }

    fn partial(&mut self) -> Option<String> {
        let grown = self.audio.len().saturating_sub(self.decoded_len);
        if grown < SAMPLE_RATE as usize || self.last_cost > Duration::from_millis(450) {
            return None;
        }
        let text = self.decode();
        if text == self.last {
            return None;
        }
        self.last = text.clone();
        Some(text)
    }

    fn endpoint(&mut self) -> bool {
        false
    }

    fn finish(&mut self, _flush: bool) -> String {
        let text = if self.audio.len() < SAMPLE_RATE as usize / 5 { String::new() } else { self.decode() };
        self.audio.clear();
        self.decoded_len = 0;
        self.last.clear();
        self.last_cost = Duration::ZERO;
        text
    }

    fn streaming(&self) -> bool {
        false
    }
}

// =============================================================================================
// Endpointing: an energy detector with an adaptive noise floor
// =============================================================================================

#[derive(Debug, Clone)]
pub struct VadConfig {
    /// Frames above the start threshold before speech counts (filters clicks).
    pub start_frames: u32,
    /// Pause that ends an utterance.
    pub end_silence_ms: u32,
    /// dB above the noise floor to start speech, and to stay in it.
    pub on_db: f32,
    pub off_db: f32,
    /// Quieter than this is never speech (dBFS).
    pub min_db: f32,
    /// An utterance ends after this long even without a pause.
    pub max_utterance_ms: u32,
}

impl Default for VadConfig {
    fn default() -> Self {
        Self { start_frames: 2, end_silence_ms: 700, on_db: 12.0, off_db: 7.0, min_db: -55.0, max_utterance_ms: 20_000 }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum VadEvent {
    None,
    /// Speech started; it began `start_frames` frames ago, at this frame index.
    Start { frame: u64 },
    /// The pause was long enough; the last voiced frame was this one.
    End { last_voiced: u64 },
}

pub struct Vad {
    pub cfg: VadConfig,
    floor_db: f32,
    in_speech: bool,
    run: u32,
    silent: u32,
    frame: u64,
    speech_start: u64,
    last_voiced: u64,
}

pub fn frame_db(frame: &[f32]) -> f32 {
    if frame.is_empty() {
        return -100.0;
    }
    let energy = frame.iter().map(|s| s * s).sum::<f32>() / frame.len() as f32;
    (10.0 * (energy + 1e-10).log10()).max(-100.0)
}

impl Vad {
    pub fn new(cfg: VadConfig) -> Self {
        Self { cfg, floor_db: -70.0, in_speech: false, run: 0, silent: 0, frame: 0, speech_start: 0, last_voiced: 0 }
    }

    pub fn frame_ms() -> u32 {
        (FRAME as u32 * 1000) / SAMPLE_RATE
    }

    pub fn in_speech(&self) -> bool {
        self.in_speech
    }

    pub fn floor_db(&self) -> f32 {
        self.floor_db
    }

    /// Time since the last voiced frame while in speech (0 when the current frame is voiced).
    pub fn silence_ms(&self) -> u32 {
        self.silent * Self::frame_ms()
    }

    pub fn speech_start_frame(&self) -> u64 {
        self.speech_start
    }

    pub fn last_voiced_frame(&self) -> u64 {
        self.last_voiced
    }

    /// Frames seen so far.
    pub fn frames(&self) -> u64 {
        self.frame
    }

    /// Feed one 20 ms frame. Returns the event, the frame's level in dBFS, and whether it was
    /// voiced.
    pub fn push(&mut self, frame: &[f32]) -> (VadEvent, f32, bool) {
        let db = frame_db(frame);
        let index = self.frame;
        if index == 0 {
            // Start from the room's level, but never so high that a voice already speaking
            // when listening starts would count as the floor.
            self.floor_db = db.clamp(-90.0, -50.0);
        }
        self.frame += 1;
        let start_at = (self.floor_db + self.cfg.on_db).max(self.cfg.min_db);
        let stay_at = (self.floor_db + self.cfg.off_db).max(self.cfg.min_db - 4.0);
        let voiced = if self.in_speech { db > stay_at } else { db > start_at };
        // The floor drops fast to quiet frames and rises slowly, slower still during speech,
        // so a talker never becomes "noise" but a fan that starts does.
        if db < self.floor_db {
            self.floor_db = self.floor_db * 0.7 + db * 0.3;
        } else {
            self.floor_db += if voiced { 0.01 } else { 0.08 };
        }
        self.floor_db = self.floor_db.clamp(-90.0, -20.0);

        let mut event = VadEvent::None;
        if !self.in_speech {
            if voiced {
                self.run += 1;
                if self.run >= self.cfg.start_frames {
                    self.in_speech = true;
                    self.silent = 0;
                    self.speech_start = index + 1 - self.run as u64;
                    self.last_voiced = index;
                    event = VadEvent::Start { frame: self.speech_start };
                }
            } else {
                self.run = 0;
            }
        } else {
            if voiced {
                self.silent = 0;
                self.last_voiced = index;
            } else {
                self.silent += 1;
            }
            let long = (index + 1 - self.speech_start) * Self::frame_ms() as u64 >= self.cfg.max_utterance_ms as u64;
            if self.silence_ms() >= self.cfg.end_silence_ms || long {
                self.in_speech = false;
                self.run = 0;
                event = VadEvent::End { last_voiced: self.last_voiced };
                self.silent = 0;
            }
        }
        (event, db, voiced)
    }

    /// End the utterance now (listening stopped).
    pub fn force_end(&mut self) -> Option<u64> {
        if !self.in_speech {
            return None;
        }
        self.in_speech = false;
        self.run = 0;
        self.silent = 0;
        Some(self.last_voiced)
    }
}

/// 0..1 for the level meter: -60 dBFS is empty, -12 dBFS is full.
pub fn meter(db: f32) -> f32 {
    ((db + 60.0) / 48.0).clamp(0.0, 1.0)
}

// =============================================================================================
// Resampling to 16 kHz mono
// =============================================================================================

/// Windowed-sinc resampler (Kaiser window, 16 zero crossings each side). Downsampling low-passes
/// just below the new Nyquist frequency first, so consonants above 8 kHz do not fold back into
/// the band the models listen to. Any ratio works (44.1 kHz too), with a precomputed table.
pub struct Resampler {
    step: f64,
    pos: f64,
    buf: Vec<f32>,
    /// The kernel's half width in input samples.
    half: f64,
    /// The kernel from 0 to `half`, `TABLE_RES` entries per input sample.
    table: Vec<f32>,
    /// The old box filter (SERIKA_VOICE_FRONTEND=boxresample), for comparisons.
    boxed: bool,
}

const TABLE_RES: usize = 256;

fn bessel_i0(x: f64) -> f64 {
    let (mut sum, mut term, mut k) = (1.0, 1.0, 1.0);
    while term > sum * 1e-12 {
        term *= (x / (2.0 * k)).powi(2);
        sum += term;
        k += 1.0;
    }
    sum
}

impl Resampler {
    pub fn new(from: u32, to: u32) -> Self {
        let step = from as f64 / to as f64;
        // Cutoff as a fraction of the input's Nyquist frequency: 92 % of the output's when
        // downsampling (7.4 kHz for 16 kHz), of the input's when upsampling.
        let fc = (1.0 / step).min(1.0) * 0.92;
        let zero_crossings = 16.0;
        let half = zero_crossings / fc;
        let beta = 8.0;
        let n = (half * TABLE_RES as f64).ceil() as usize + 2;
        let norm = bessel_i0(beta);
        let table = (0..n)
            .map(|i| {
                let d = i as f64 / TABLE_RES as f64;
                let r = (d / half).min(1.0);
                let window = bessel_i0(beta * (1.0 - r * r).sqrt()) / norm;
                let x = std::f64::consts::PI * fc * d;
                let sinc = if x.abs() < 1e-9 { 1.0 } else { x.sin() / x };
                (fc * sinc * window) as f32
            })
            .collect();
        let boxed = std::env::var("SERIKA_VOICE_FRONTEND").map(|f| f.contains("boxresample")).unwrap_or(false);
        let pad = if boxed { 0 } else { half.ceil() as usize };
        Self { step, pos: pad as f64, buf: vec![0.0; pad], half, table, boxed }
    }

    /// How many input samples an output lags behind: feed this many zeros to flush the end.
    pub fn lookahead(&self) -> usize {
        self.half.ceil() as usize + 2
    }

    fn kernel(&self, d: f64) -> f32 {
        let x = d.abs() * TABLE_RES as f64;
        let i = x as usize;
        if i + 1 >= self.table.len() {
            return 0.0;
        }
        let frac = (x - i as f64) as f32;
        self.table[i] * (1.0 - frac) + self.table[i + 1] * frac
    }

    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if (self.step - 1.0).abs() < 1e-9 {
            out.extend_from_slice(input);
            return;
        }
        if self.boxed {
            return self.process_box(input, out);
        }
        self.buf.extend_from_slice(input);
        while self.pos + self.half + 1.0 < self.buf.len() as f64 {
            let lo = (self.pos - self.half).ceil().max(0.0) as usize;
            let hi = ((self.pos + self.half).floor() as usize).min(self.buf.len() - 1);
            let mut acc = 0.0f32;
            for (i, s) in self.buf[lo..=hi].iter().enumerate() {
                acc += s * self.kernel(self.pos - (lo + i) as f64);
            }
            out.push(acc);
            self.pos += self.step;
        }
        let drop = ((self.pos - self.half).floor() as isize - 1).max(0) as usize;
        if drop > 0 {
            let drop = drop.min(self.buf.len());
            self.buf.drain(..drop);
            self.pos -= drop as f64;
        }
    }

    fn process_box(&mut self, input: &[f32], out: &mut Vec<f32>) {
        self.buf.extend_from_slice(input);
        let half = (self.step / 2.0).max(0.5);
        while self.pos + half + 1.0 < self.buf.len() as f64 {
            let value = if self.step > 1.0 {
                let lo = (self.pos - half).ceil().max(0.0) as usize;
                let hi = ((self.pos + half).floor() as usize).min(self.buf.len() - 1);
                let slice = &self.buf[lo..=hi.max(lo)];
                slice.iter().sum::<f32>() / slice.len() as f32
            } else {
                let i = self.pos.floor() as usize;
                let frac = (self.pos - i as f64) as f32;
                self.buf[i] * (1.0 - frac) + self.buf[(i + 1).min(self.buf.len() - 1)] * frac
            };
            out.push(value);
            self.pos += self.step;
        }
        let drop = ((self.pos - half).floor() as isize - 1).max(0) as usize;
        if drop > 0 {
            let drop = drop.min(self.buf.len());
            self.buf.drain(..drop);
            self.pos -= drop as f64;
        }
    }
}

// =============================================================================================
// Words, stop words and instant commands
// =============================================================================================

#[derive(Debug, Clone, PartialEq)]
pub struct Word {
    /// Lowercase, without punctuation, with common mishearings fixed ("write" → "right").
    pub norm: String,
    /// As heard.
    pub raw: String,
}

fn alias(word: &str) -> &str {
    match word {
        "write" | "rite" | "wright" | "righ" | "ride" => "right",
        "scrolled" | "scrawled" | "scrolls" | "scrawl" => "scroll",
        "of" | "op" => "up",
        "tub" | "teb" => "tab",
        "lef" => "left",
        "esc" => "escape",
        "jumps" | "jumped" => "jump",
        "clicks" | "clicked" | "klick" => "click",
        "okay" => "ok",
        other => other,
    }
}

pub fn words(text: &str) -> Vec<Word> {
    text.split_whitespace()
        .filter_map(|raw| {
            let cleaned: String = raw
                .chars()
                .filter(|c| c.is_alphanumeric() || *c == '\'')
                .flat_map(char::to_lowercase)
                .collect();
            let cleaned = cleaned.trim_matches('\'').to_string();
            (!cleaned.is_empty()).then(|| Word { norm: alias(&cleaned).to_string(), raw: raw.to_string() })
        })
        .collect()
}

/// A whole utterance that is a command to Serika rather than text: "stop" (stop Pilot or the
/// reply) and "send" (send the message box). Short and unambiguous only, so "stop the music
/// in Spotify" stays a request.
pub fn classify_utterance(text: &str) -> Option<&'static str> {
    const FILLER: &[&str] = &["please", "now", "ok", "hey", "pilot", "serika", "it", "that", "just", "oh", "um", "uh", "right", "everything", "all", "the", "message"];
    let all = words(text);
    if all.is_empty() || all.len() > 4 {
        return None;
    }
    let core: Vec<&str> = all.iter().map(|w| w.norm.as_str()).filter(|w| !FILLER.contains(w)).collect();
    if core.is_empty() {
        return None;
    }
    if core.iter().all(|w| matches!(*w, "stop" | "cancel" | "abort" | "halt")) {
        return Some("stop");
    }
    if core == ["send"] {
        return Some("send");
    }
    None
}

// ---- "Hey Serika" ----------------------------------------------------------------------------

fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut row = vec![i + 1; b.len() + 1];
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            row[j + 1] = (prev[j] + cost).min(prev[j + 1] + 1).min(row[j] + 1);
        }
        prev = row;
    }
    prev[b.len()]
}

/// How far a heard word (or two run together) is from "serika". The English models have never
/// seen the name, so it comes out as "sarika", "serica", "sir rika", "siri ka" or "erica".
fn name_distance(heard: &str) -> usize {
    let heard: String = heard.chars().filter(|c| c.is_ascii_alphabetic()).collect();
    if heard.len() < 4 || heard.len() > 9 {
        return usize::MAX;
    }
    // c and k sound the same here; a doubled r or e is the same name.
    let fold = |s: &str| s.replace('c', "k").replace("rr", "r").replace("ee", "e");
    edit_distance(&fold(&heard), "serika")
}

const GREETINGS: &[&str] = &["hey", "hi", "hay", "ok", "yo", "hello", "a", "hei"];

/// Where a wake phrase ("hey Serika", "okay Serika", "Serika,") ends at the start of what was
/// heard: the number of words it takes, or None. A greeting lets the name be heard loosely;
/// the name alone must be close, so "Erica called" does not wake it.
pub fn wake_phrase(all: &[Word]) -> Option<usize> {
    let norm = |i: usize| all.get(i).map(|w| w.norm.as_str());
    // Skip a filler before the greeting ("um hey serika").
    let mut start = 0;
    if matches!(norm(0), Some("um" | "uh" | "oh")) {
        start = 1;
    }
    let greeted = norm(start).is_some_and(|w| GREETINGS.contains(&w));
    let name_at = if greeted { start + 1 } else { start };
    // Two letters off only after a greeting and for a word long enough ("hey eric" stays out).
    let limit = |heard: &str| match (greeted, heard.len()) {
        (false, _) => 0,
        (true, 0..=4) => 1,
        (true, _) => 2,
    };
    if let Some(one) = norm(name_at) {
        if name_distance(one) <= limit(one) {
            return Some(name_at + 1);
        }
        // The greeting run into the name: "hayserica", "heyserika".
        if !greeted {
            for greeting in ["hey", "hay", "hei", "hi", "okay", "ok"] {
                if let Some(name) = one.strip_prefix(greeting) {
                    if name.len() >= 5 && name_distance(name) <= 1 {
                        return Some(name_at + 1);
                    }
                }
            }
        }
    }
    // Two words run together: "sir rika", "siri ka", "sa reeka".
    if let (Some(a), Some(b)) = (norm(name_at), norm(name_at + 1)) {
        let joined = format!("{a}{b}");
        if a.len() <= 4 && name_distance(&joined) <= limit(&joined) {
            return Some(name_at + 2);
        }
    }
    None
}

/// What was said after the wake phrase, or None when there was no wake phrase.
pub fn after_wake(text: &str) -> Option<String> {
    let all = words(text);
    let n = wake_phrase(&all)?;
    let rest: Vec<&str> = text.split_whitespace().skip(n).collect();
    Some(capitalize(rest.join(" ").trim_start_matches([',', '.', '!', '?', ' '])))
}

/// Whether a spoken request needs Pilot (the screen, mouse and keyboard) rather than a chat
/// reply: it names something on the computer to open, click, type into or look at.
pub fn needs_computer(text: &str) -> bool {
    let all = words(text);
    if all.is_empty() {
        return false;
    }
    let has = |w: &str| all.iter().any(|x| x.norm == w);
    let first = all[0].norm.as_str();
    let first = if matches!(first, "please" | "can" | "could" | "would") {
        // "can you open ..." / "please open ..."
        all.iter().map(|w| w.norm.as_str()).find(|w| !matches!(*w, "please" | "can" | "could" | "would" | "you" | "will"))
            .unwrap_or("")
    } else {
        first
    };
    const VERBS: &[&str] = &[
        "open", "launch", "start", "close", "quit", "click", "tap", "type", "press", "scroll", "play", "pause", "mute",
        "unmute", "minimize", "minimise", "maximize", "maximise", "switch", "go", "navigate", "browse", "visit", "show",
        "turn", "drag", "select", "fill", "log", "sign", "download", "install", "uninstall", "screenshot", "move",
        "resize", "focus", "search", "google", "watch", "listen", "send", "reply", "email", "message", "book", "order",
        "take", "buy", "set", "change", "enable", "disable", "rename", "delete", "save", "copy", "paste", "zoom",
    ];
    const THINGS: &[&str] = &[
        "screen", "window", "windows", "tab", "tabs", "browser", "chrome", "edge", "firefox", "safari", "desktop",
        "folder", "explorer", "finder", "app", "apps", "application", "spotify", "youtube", "settings", "button",
        "website", "site", "page", "link", "menu", "taskbar", "dock", "mouse", "cursor", "keyboard", "volume",
        "bluetooth", "wifi", "notepad", "word", "excel", "outlook", "gmail", "discord", "slack", "steam", "game",
        "terminal", "vscode", "file", "files", "downloads", "documents", "music", "video", "calendar", "email", "inbox",
        "screenshot",
    ];
    // "on my screen", "in chrome", "the window": a thing on the computer is enough with any verb.
    let address = |raw: &str| {
        let raw = raw.trim_end_matches(['.', ',', '!', '?']);
        raw.contains('.') && !raw.starts_with('.') && raw.chars().any(|c| c.is_ascii_alphabetic())
    };
    let thing = all.iter().any(|w| THINGS.contains(&w.norm.as_str()) || address(&w.raw));
    // Plain questions stay in the chat: "what is a window function".
    let question = matches!(first, "what" | "why" | "how" | "who" | "when" | "explain" | "tell" | "is" | "are" | "does" | "do");
    if question {
        return has("screen") || (has("on") && has("my") && thing);
    }
    VERBS.contains(&first) && (thing || matches!(first, "open" | "launch" | "click" | "type" | "scroll" | "minimize" | "minimise" | "maximize" | "maximise" | "screenshot"))
}

// ---- Talking over Serika ---------------------------------------------------------------------

/// The share of the heard words that are also in what Serika is saying.
fn overlap(heard: &str, spoken: &str) -> (usize, f32) {
    let heard = words(heard);
    if heard.is_empty() {
        return (0, 0.0);
    }
    let spoken: std::collections::HashSet<String> = words(spoken).into_iter().map(|w| w.norm).collect();
    let shared = heard.iter().filter(|w| spoken.contains(&w.norm)).count();
    (heard.len(), shared as f32 / heard.len() as f32)
}

/// The microphone hears Serika's own reply coming out of the speakers (no headphones).
pub fn is_echo(heard: &str, spoken: &str) -> bool {
    let (n, share) = overlap(heard, spoken);
    n > 0 && share >= 0.6
}

/// Someone talks over Serika: two or more words, mostly not hers. Her own voice coming back
/// through the microphone is transcribed as her words, so it does not interrupt her.
pub fn is_barge_in(heard: &str, spoken: &str) -> bool {
    let (n, share) = overlap(heard, spoken);
    if n == 1 {
        // One word is enough when it says "be quiet".
        let w = words(heard).remove(0).norm;
        return share < 0.5 && matches!(w.as_str(), "stop" | "wait" | "pause" | "quiet" | "enough" | "cancel" | "shush" | "hush");
    }
    n >= 2 && share < 0.5
}

/// Make all-caps engine output read like a sentence; leave cased text (Whisper) alone.
pub fn tidy(text: &str) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().any(|c| c.is_lowercase()) || !text.chars().any(|c| c.is_uppercase()) {
        return text;
    }
    let lower = text.to_lowercase();
    let mut out: Vec<String> = lower
        .split(' ')
        .map(|w| match w {
            "i" => "I".to_string(),
            w if w.starts_with("i'") => format!("I{}", &w[1..]),
            w => w.to_string(),
        })
        .collect();
    if let Some(first) = out.first_mut() {
        let mut chars = first.chars();
        if let Some(c) = chars.next() {
            *first = c.to_uppercase().collect::<String>() + chars.as_str();
        }
    }
    out.join(" ")
}

/// A spoken command and what it does. Saved in the app's settings as JSON.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Binding {
    /// What you say, one or more words.
    pub say: String,
    /// tap | hold | release | holdnext | click | scroll | press | type
    #[serde(rename = "do")]
    pub action: String,
    /// A key or combination for tap and hold ("right", "space", "ctrl+s").
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub key: String,
    /// left | right | middle, for click.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub button: String,
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    pub count: u8,
    /// Lines to scroll; positive is up.
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub amount: i32,
    /// Only while this program is in front (its file name without .exe, any case).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub app: String,
}

fn is_zero_u8(v: &u8) -> bool {
    *v == 0
}
fn is_zero_i32(v: &i32) -> bool {
    *v == 0
}

impl Binding {
    fn new(say: &str, action: &str) -> Self {
        Self { say: say.into(), action: action.into(), key: String::new(), button: String::new(), count: 0, amount: 0, app: String::new() }
    }
    fn key(say: &str, action: &str, key: &str) -> Self {
        Self { key: key.into(), ..Self::new(say, action) }
    }
}

pub fn default_bindings() -> Vec<Binding> {
    vec![
        Binding::key("right", "tap", "right"),
        Binding::key("left", "tap", "left"),
        Binding::key("up", "tap", "up"),
        Binding::key("down", "tap", "down"),
        Binding::key("jump", "tap", "space"),
        Binding::key("space", "tap", "space"),
        Binding::key("enter", "tap", "enter"),
        Binding::key("escape", "tap", "escape"),
        Binding::key("tab", "tap", "tab"),
        Binding::new("hold", "holdnext"),
        Binding::new("stop", "release"),
        Binding::new("release", "release"),
        Binding { button: "left".into(), count: 1, ..Binding::new("click", "click") },
        Binding { button: "right".into(), count: 1, ..Binding::new("right click", "click") },
        Binding { button: "left".into(), count: 2, ..Binding::new("double click", "click") },
        Binding { amount: 5, ..Binding::new("scroll up", "scroll") },
        Binding { amount: -5, ..Binding::new("scroll down", "scroll") },
        Binding::new("press", "press"),
        Binding::new("type", "type"),
    ]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

/// What an instant command does to the computer.
#[derive(Debug, Clone, PartialEq)]
pub enum InstantAction {
    Tap(KeyCombo),
    /// Key down until "stop"/"release" (or listening ends).
    Hold(KeyCombo),
    /// Release held keys; with none held, stop Pilot.
    Release,
    Click { button: MouseButton, count: u8 },
    /// Lines, positive is up.
    Scroll(i32),
    Text(String),
}

#[derive(Debug, Clone, PartialEq)]
enum Act {
    Tap(KeyCombo),
    Hold(KeyCombo),
    Release,
    HoldNext,
    Click(MouseButton, u8),
    Scroll(i32),
    Press,
    Type,
}

#[derive(Debug, Clone)]
struct Compiled {
    words: Vec<String>,
    act: Act,
    app: String,
    say: String,
}

/// Fired by the matcher: what to do and how to show it ("→ Right").
#[derive(Debug, Clone, PartialEq)]
pub struct Fired {
    pub action: InstantAction,
    pub label: String,
}

/// Where the matcher is in the current utterance.
#[derive(Debug, Default, Clone)]
pub struct MatchState {
    /// Words already used by commands.
    pub consumed: usize,
    /// The utterance turned out to be ordinary speech; no more commands in it.
    pub text: bool,
    pub fired: usize,
}

enum Hit {
    /// A command of `len` words starts here; `longer` when more words could make a longer one.
    Full { len: usize, index: usize, longer: bool },
    /// The words so far start a longer command.
    Prefix,
    None,
}

pub struct Matcher {
    bindings: Vec<Compiled>,
    /// Game mode: every word is a command (others are dropped) and commands fire as soon as
    /// they are heard.
    pub game: bool,
}

fn key_label(combo: &KeyCombo) -> String {
    if combo.modifiers.is_empty() {
        match combo.key {
            KeyName::Right => return "→".into(),
            KeyName::Left => return "←".into(),
            KeyName::Up => return "↑".into(),
            KeyName::Down => return "↓".into(),
            KeyName::Space => return "Space".into(),
            KeyName::Enter => return "Enter".into(),
            KeyName::Escape => return "Esc".into(),
            _ => {}
        }
    }
    combo.label()
}

fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

impl Matcher {
    /// Compile bindings; ones that make no sense are skipped and described in the errors.
    pub fn new(bindings: &[Binding], game: bool) -> (Self, Vec<String>) {
        let mut out = Vec::new();
        let mut errors = Vec::new();
        for b in bindings {
            let phrase: Vec<String> = words(&b.say).into_iter().map(|w| w.norm).collect();
            if phrase.is_empty() {
                continue;
            }
            let act = match b.action.as_str() {
                "tap" | "hold" => match parse_combo(&b.key) {
                    Ok(combo) if b.action == "tap" => Act::Tap(combo),
                    Ok(combo) => Act::Hold(combo),
                    Err(err) => {
                        errors.push(format!("\"{}\": {err}", b.say));
                        continue;
                    }
                },
                "release" => Act::Release,
                "holdnext" => Act::HoldNext,
                "click" => Act::Click(
                    match b.button.as_str() {
                        "right" => MouseButton::Right,
                        "middle" => MouseButton::Middle,
                        _ => MouseButton::Left,
                    },
                    b.count.clamp(1, 3),
                ),
                "scroll" => Act::Scroll(if b.amount == 0 { 3 } else { b.amount.clamp(-50, 50) }),
                "press" => Act::Press,
                "type" => Act::Type,
                other => {
                    errors.push(format!("\"{}\": unknown action \"{other}\"", b.say));
                    continue;
                }
            };
            out.push(Compiled { words: phrase, act, app: b.app.trim().to_lowercase(), say: b.say.trim().to_string() });
        }
        (Self { bindings: out, game }, errors)
    }

    fn active<'a>(&'a self, app: Option<&'a str>) -> impl Iterator<Item = (usize, &'a Compiled)> + 'a {
        self.bindings
            .iter()
            .enumerate()
            .filter(move |(_, b)| b.app.is_empty() || app.map(|a| a.eq_ignore_ascii_case(&b.app)).unwrap_or(false))
    }

    fn hit(&self, rest: &[Word], app: Option<&str>) -> Hit {
        if rest.is_empty() {
            return Hit::None;
        }
        let mut best: Option<(usize, usize, bool)> = None; // len, index, app-specific
        let mut prefix = false;
        let mut longer = false;
        for (index, b) in self.active(app) {
            let n = b.words.len();
            if rest.len() >= n && rest[..n].iter().zip(&b.words).all(|(w, p)| &w.norm == p) {
                let specific = !b.app.is_empty();
                let better = match best {
                    None => true,
                    Some((len, _, was_specific)) => n > len || (n == len && specific && !was_specific),
                };
                if better {
                    best = Some((n, index, specific));
                }
            } else if rest.len() < n && b.words[..rest.len()].iter().zip(rest).all(|(p, w)| &w.norm == p) {
                prefix = true;
                longer = true;
            }
        }
        match best {
            Some((len, index, _)) => Hit::Full { len, index, longer: longer && len == rest.len() },
            None if prefix => Hit::Prefix,
            None => Hit::None,
        }
    }

    fn label(&self, b: &Compiled, action: &InstantAction) -> String {
        match action {
            InstantAction::Tap(combo) => {
                let key = key_label(combo);
                let say = capitalize(&b.say);
                if matches!(combo.key, KeyName::Right | KeyName::Left | KeyName::Up | KeyName::Down) && combo.modifiers.is_empty() {
                    format!("{key} {say}")
                } else if say.eq_ignore_ascii_case(&key) {
                    say
                } else {
                    format!("{say} · {key}")
                }
            }
            InstantAction::Hold(combo) => format!("Hold {}", key_label(combo)),
            InstantAction::Release => capitalize(&b.say),
            InstantAction::Click { button, count } => match (button, count) {
                (MouseButton::Right, _) => "Right click".into(),
                (MouseButton::Middle, _) => "Middle click".into(),
                (_, 2) => "Double click".into(),
                (_, 3) => "Triple click".into(),
                _ => "Click".into(),
            },
            InstantAction::Scroll(n) => if *n > 0 { "Scroll ↑".into() } else { "Scroll ↓".into() },
            InstantAction::Text(text) => format!("Type “{text}”"),
        }
    }

    /// Look at the utterance's words so far and fire what is certain.
    ///
    /// `committed`: there has been a short pause after the last word (or the utterance ended).
    /// `last`: the utterance ended. Outside game mode a command fires only when a pause or
    /// another command follows it, so "right now open the settings" stays a sentence.
    pub fn step(&self, words: &[Word], committed: bool, last: bool, st: &mut MatchState, app: Option<&str>) -> Vec<Fired> {
        let mut out = Vec::new();
        if st.text {
            return out;
        }
        let ready = committed || last;
        let mut i = st.consumed;
        while i < words.len() {
            let rest = &words[i..];
            match self.hit(rest, app) {
                Hit::Full { len, index, longer } => {
                    let at_end = i + len == words.len();
                    if at_end && longer && !ready {
                        break; // "right" may still become "right click"
                    }
                    let b = &self.bindings[index];
                    // Dynamic commands read the words after them.
                    let (action, used) = match &b.act {
                        Act::Tap(c) => (InstantAction::Tap(c.clone()), len),
                        Act::Hold(c) => (InstantAction::Hold(c.clone()), len),
                        Act::Release => (InstantAction::Release, len),
                        Act::Click(button, count) => (InstantAction::Click { button: *button, count: *count }, len),
                        Act::Scroll(n) => (InstantAction::Scroll(*n), len),
                        Act::HoldNext => {
                            let after = &rest[len..];
                            match self.hit(after, app) {
                                Hit::Full { len: l2, index: i2, longer: ext } => {
                                    if i + len + l2 == words.len() && ext && !ready {
                                        break;
                                    }
                                    match &self.bindings[i2].act {
                                        Act::Tap(c) | Act::Hold(c) => (InstantAction::Hold(c.clone()), len + l2),
                                        _ if self.game => {
                                            i += len;
                                            st.consumed = i;
                                            continue;
                                        }
                                        _ => {
                                            st.text = true;
                                            break;
                                        }
                                    }
                                }
                                Hit::Prefix | Hit::None if after.is_empty() || matches!(self.hit(after, app), Hit::Prefix) => {
                                    // "hold" waits for its key until the utterance ends.
                                    if !last {
                                        break;
                                    }
                                    if self.game {
                                        i += len;
                                        st.consumed = i;
                                        continue;
                                    }
                                    st.text = true;
                                    break;
                                }
                                _ => {
                                    if self.game {
                                        i += len;
                                        st.consumed = i;
                                        continue;
                                    }
                                    st.text = true;
                                    break;
                                }
                            }
                        }
                        Act::Press => match spoken_key(&rest[len..]) {
                            Some((combo, n)) => {
                                if i + len + n == words.len() && !last {
                                    break; // "press control" may go on with "s"
                                }
                                (InstantAction::Tap(combo), len + n)
                            }
                            None => {
                                if !last && rest.len() - len < 3 {
                                    break;
                                }
                                if self.game {
                                    i += len;
                                    st.consumed = i;
                                    continue;
                                }
                                st.text = true;
                                break;
                            }
                        },
                        Act::Type => {
                            if !last {
                                break;
                            }
                            let text = rest[len..].iter().map(|w| w.raw.as_str()).collect::<Vec<_>>().join(" ");
                            if text.is_empty() {
                                i += len;
                                st.consumed = i;
                                continue;
                            }
                            (InstantAction::Text(text), rest.len())
                        }
                    };
                    if !self.game && !ready && i + used == words.len() {
                        break; // wait for a pause after it
                    }
                    if !self.game && i + used < words.len() && !matches!(b.act, Act::Type) {
                        // Followed by more words: fire only when they are a command too.
                        if matches!(self.hit(&words[i + used..], app), Hit::None) {
                            st.text = true;
                            break;
                        }
                    }
                    let label = self.label(b, &action);
                    out.push(Fired { action, label });
                    i += used;
                    st.consumed = i;
                    st.fired += 1;
                }
                Hit::Prefix => {
                    // "scroll" waits for "up" or "down" until the phrase ends.
                    if !last {
                        break;
                    }
                    if self.game {
                        i += 1;
                        st.consumed = i;
                        continue;
                    }
                    st.text = true;
                    break;
                }
                Hit::None => {
                    // The last word of a partial may still be growing ("Spa" → "Space").
                    if i + 1 == words.len() && !ready {
                        break;
                    }
                    if self.game {
                        i += 1;
                        st.consumed = i;
                        continue;
                    }
                    st.text = true;
                    break;
                }
            }
        }
        out
    }
}

/// A letter said by its name ("ess" → s), as engines often write it.
fn letter_name(word: &str) -> Option<&'static str> {
    Some(match word {
        "ay" | "eh" => "a",
        "bee" | "be" => "b",
        "see" | "sea" | "cee" => "c",
        "dee" => "d",
        "ee" => "e",
        "ef" | "eff" => "f",
        "gee" => "g",
        "aitch" | "age" => "h",
        "eye" => "i",
        "jay" => "j",
        "kay" | "okay" => "k",
        "el" | "ell" => "l",
        "em" => "m",
        "en" => "n",
        "oh" => "o",
        "pee" | "pea" => "p",
        "cue" | "queue" => "q",
        "are" | "ar" => "r",
        "ess" | "es" | "us" | "as" => "s",
        "tee" | "tea" => "t",
        "you" => "u",
        "vee" => "v",
        "ex" => "x",
        "why" => "y",
        "zed" | "zee" => "z",
        _ => return None,
    })
}

/// "control s", "f five", "page down", "shift tab", "a", "7" → a key combination and how many
/// words it took.
pub fn spoken_key(words: &[Word]) -> Option<(KeyCombo, usize)> {
    let mut modifiers: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < words.len() {
        let m = match words[i].norm.as_str() {
            "control" | "ctrl" | "ctl" => "ctrl",
            "shift" => "shift",
            "alt" | "option" | "altar" => "alt",
            "command" | "cmd" | "windows" | "win" | "super" | "meta" => "cmd",
            _ => break,
        };
        modifiers.push(m);
        i += 1;
    }
    let first = words.get(i)?.norm.as_str();
    let number = |w: &str| -> Option<u8> {
        Some(match w {
            "zero" => 0,
            "one" | "won" => 1,
            "two" | "to" | "too" => 2,
            "three" => 3,
            "four" | "for" => 4,
            "five" => 5,
            "six" => 6,
            "seven" => 7,
            "eight" | "ate" => 8,
            "nine" => 9,
            "ten" => 10,
            "eleven" => 11,
            "twelve" => 12,
            other => return other.parse().ok(),
        })
    };
    let (key, used): (String, usize) = match first {
        "page" => match words.get(i + 1).map(|w| w.norm.as_str()) {
            Some("up") => ("pageup".into(), 2),
            Some("down") => ("pagedown".into(), 2),
            _ => return None,
        },
        "f" | "eff" => match words.get(i + 1).and_then(|w| number(&w.norm)) {
            Some(n) if (1..=12).contains(&n) => (format!("f{n}"), 2),
            _ => ("f".into(), 1),
        },
        "space" | "enter" | "return" | "tab" | "escape" | "backspace" | "delete" | "home" | "end" | "up" | "down" | "left" | "right" | "insert" => (first.to_string(), 1),
        "plus" | "minus" => (first.to_string(), 1),
        w if w.len() == 1 => (w.to_string(), 1),
        w if letter_name(w).is_some() => (letter_name(w).unwrap_or_default().to_string(), 1),
        w if w.len() <= 3 && w.starts_with('f') && w[1..].parse::<u8>().is_ok() => (w.to_string(), 1),
        w => match number(w) {
            Some(n) if n <= 9 => (n.to_string(), 1),
            _ => return None,
        },
    };
    let mut text = modifiers.join("+");
    if !text.is_empty() {
        text.push('+');
    }
    text.push_str(&key);
    parse_combo(&text).ok().map(|combo| (combo, i + used))
}

// =============================================================================================
// Instant input: firing keys and clicks
// =============================================================================================

/// Where instant commands land. Kept small so it can move onto Pilot's own input layer
/// (`ComputerHost::instant`) without touching the rest of this file.
pub trait InstantSink: Send {
    fn key(&mut self, combo: &KeyCombo, down: bool) -> Result<(), String>;
    fn click(&mut self, button: MouseButton, count: u8) -> Result<(), String>;
    fn scroll(&mut self, lines: i32) -> Result<(), String>;
    fn text(&mut self, text: &str) -> Result<(), String>;
}

/// The input layer instant commands use.
///
/// Switch-over to Pilot's own input layer (`ComputerHost::instant`, which marks the input as
/// Pilot's for the takeover watcher on macOS and X11 too): replace the line below with
/// `if let Some(c) = computer { return Box::new(PilotSink(c.clone())); } Box::new(NativeSink::default())`.
fn make_sink(computer: Option<&crate::computer::ComputerHost>) -> Box<dyn InstantSink> {
    // Pilot's own input layer when there is one: its takeover watcher then knows the input is
    // Pilot's on every platform. The native sink covers the CLI and windows without Pilot.
    if let Some(c) = computer {
        return Box::new(PilotSink(c.clone()));
    }
    Box::new(NativeSink::default())
}

/// Instant input made here: SendInput with scan codes on Windows (games read scan codes, and
/// Pilot's watcher sees the injected flag, so it is not taken for the user taking over), enigo
/// (the library Pilot uses) for the mouse, for text, and for keys on macOS and Linux.
#[derive(Default)]
pub struct NativeSink {
    enigo: Option<enigo::Enigo>,
}

impl NativeSink {
    fn enigo(&mut self) -> Result<&mut enigo::Enigo, String> {
        if self.enigo.is_none() {
            let settings = enigo::Settings { open_prompt_to_get_permissions: false, release_keys_when_dropped: true, ..Default::default() };
            self.enigo = Some(enigo::Enigo::new(&settings).map_err(|err| format!("could not start keyboard and mouse input: {err}"))?);
        }
        Ok(self.enigo.as_mut().expect("just set"))
    }
}

#[cfg(windows)]
mod winput {
    use super::*;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;

    /// Virtual key, and whether it is an extended key (arrows, navigation, right-hand keys).
    fn vk(key: &KeyName) -> Option<(u16, bool, bool)> {
        // (vk, extended, needs shift)
        Some(match key {
            KeyName::Char(c) => {
                // SAFETY: plain lookup in the current keyboard layout.
                let code = unsafe { VkKeyScanW(*c as u16) };
                if code == -1 {
                    return None;
                }
                ((code & 0xff) as u16, false, (code >> 8) & 1 == 1)
            }
            KeyName::Enter => (0x0D, false, false),
            KeyName::Tab => (0x09, false, false),
            KeyName::Escape => (0x1B, false, false),
            KeyName::Backspace => (0x08, false, false),
            KeyName::Delete => (0x2E, true, false),
            KeyName::Space => (0x20, false, false),
            KeyName::Home => (0x24, true, false),
            KeyName::End => (0x23, true, false),
            KeyName::PageUp => (0x21, true, false),
            KeyName::PageDown => (0x22, true, false),
            KeyName::Up => (0x26, true, false),
            KeyName::Down => (0x28, true, false),
            KeyName::Left => (0x25, true, false),
            KeyName::Right => (0x27, true, false),
            KeyName::Insert => (0x2D, true, false),
            KeyName::CapsLock => (0x14, false, false),
            KeyName::PrintScreen => (0x2C, true, false),
            KeyName::F(n) => (0x70 + (*n as u16).saturating_sub(1), false, false),
            KeyName::VolumeUp => (0xAF, false, false),
            KeyName::VolumeDown => (0xAE, false, false),
            KeyName::VolumeMute => (0xAD, false, false),
            KeyName::PlayPause => (0xB3, false, false),
            KeyName::None => return None,
        })
    }

    fn modifier_vk(m: Modifier) -> (u16, bool) {
        match m {
            Modifier::Ctrl => (0x11, false),
            Modifier::Shift => (0x10, false),
            Modifier::Alt => (0x12, false),
            Modifier::Meta => (0x5B, true),
        }
    }

    fn input(vk: u16, extended: bool, up: bool) -> INPUT {
        // SAFETY: plain lookup.
        let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } as u16;
        // Media keys have no scan code; send those by virtual key.
        let by_scan = scan != 0 && !(0xAD..=0xB7).contains(&vk);
        let mut flags = if by_scan { KEYEVENTF_SCANCODE } else { 0 };
        if extended {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        if up {
            flags |= KEYEVENTF_KEYUP;
        }
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: if by_scan { 0 } else { vk }, wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
        }
    }

    pub fn key(combo: &KeyCombo, down: bool) -> Result<(), String> {
        let mut mods: Vec<(u16, bool)> = combo.modifiers.iter().map(|m| modifier_vk(*m)).collect();
        let main = vk(&combo.key);
        if combo.key != KeyName::None && main.is_none() {
            return Err(format!("this keyboard has no key for {}", combo.label()));
        }
        if let Some((_, _, true)) = main {
            if !mods.contains(&(0x10, false)) {
                mods.push((0x10, false));
            }
        }
        let mut inputs = Vec::new();
        if down {
            for (vk, ext) in &mods {
                inputs.push(input(*vk, *ext, false));
            }
            if let Some((vk, ext, _)) = main {
                inputs.push(input(vk, ext, false));
            }
        } else {
            if let Some((vk, ext, _)) = main {
                inputs.push(input(vk, ext, true));
            }
            for (vk, ext) in mods.iter().rev() {
                inputs.push(input(*vk, *ext, true));
            }
        }
        // SAFETY: the array outlives the call and its length and element size are passed.
        let sent = unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), std::mem::size_of::<INPUT>() as i32) };
        if sent as usize != inputs.len() {
            return Err("Windows refused the key press (an app running as administrator ignores input from normal apps)".into());
        }
        Ok(())
    }
}

#[cfg(not(windows))]
fn enigo_key(key: &KeyName) -> Option<enigo::Key> {
    use enigo::Key;
    Some(match key {
        KeyName::Char(c) => Key::Unicode(*c),
        KeyName::Enter => Key::Return,
        KeyName::Tab => Key::Tab,
        KeyName::Escape => Key::Escape,
        KeyName::Backspace => Key::Backspace,
        KeyName::Delete => Key::Delete,
        KeyName::Space => Key::Space,
        KeyName::Home => Key::Home,
        KeyName::End => Key::End,
        KeyName::PageUp => Key::PageUp,
        KeyName::PageDown => Key::PageDown,
        KeyName::Up => Key::UpArrow,
        KeyName::Down => Key::DownArrow,
        KeyName::Left => Key::LeftArrow,
        KeyName::Right => Key::RightArrow,
        KeyName::CapsLock => Key::CapsLock,
        KeyName::VolumeUp => Key::VolumeUp,
        KeyName::VolumeDown => Key::VolumeDown,
        KeyName::VolumeMute => Key::VolumeMute,
        KeyName::PlayPause => Key::MediaPlayPause,
        KeyName::F(n) => match n {
            1 => Key::F1,
            2 => Key::F2,
            3 => Key::F3,
            4 => Key::F4,
            5 => Key::F5,
            6 => Key::F6,
            7 => Key::F7,
            8 => Key::F8,
            9 => Key::F9,
            10 => Key::F10,
            11 => Key::F11,
            _ => Key::F12,
        },
        _ => return None,
    })
}

impl InstantSink for NativeSink {
    #[cfg(windows)]
    fn key(&mut self, combo: &KeyCombo, down: bool) -> Result<(), String> {
        winput::key(combo, down)
    }

    #[cfg(not(windows))]
    fn key(&mut self, combo: &KeyCombo, down: bool) -> Result<(), String> {
        use enigo::{Direction, Key, Keyboard};
        let direction = if down { Direction::Press } else { Direction::Release };
        let mods: Vec<Key> = combo
            .modifiers
            .iter()
            .map(|m| match m {
                Modifier::Ctrl => Key::Control,
                Modifier::Shift => Key::Shift,
                Modifier::Alt => Key::Alt,
                Modifier::Meta => Key::Meta,
            })
            .collect();
        let main = enigo_key(&combo.key);
        let enigo = self.enigo()?;
        let err = |e: enigo::InputError| format!("could not press a key: {e}");
        if down {
            for m in &mods {
                enigo.key(*m, direction).map_err(err)?;
            }
            if let Some(k) = main {
                enigo.key(k, direction).map_err(err)?;
            }
        } else {
            if let Some(k) = main {
                enigo.key(k, direction).map_err(err)?;
            }
            for m in mods.iter().rev() {
                enigo.key(*m, direction).map_err(err)?;
            }
        }
        Ok(())
    }

    fn click(&mut self, button: MouseButton, count: u8) -> Result<(), String> {
        use enigo::Mouse;
        let b = match button {
            MouseButton::Left => enigo::Button::Left,
            MouseButton::Right => enigo::Button::Right,
            MouseButton::Middle => enigo::Button::Middle,
        };
        let enigo = self.enigo()?;
        for n in 0..count.max(1) {
            if n > 0 {
                std::thread::sleep(Duration::from_millis(40));
            }
            enigo.button(b, enigo::Direction::Click).map_err(|err| format!("could not click: {err}"))?;
        }
        Ok(())
    }

    fn scroll(&mut self, lines: i32) -> Result<(), String> {
        use enigo::Mouse;
        // enigo scrolls down for positive lengths.
        self.enigo()?.scroll(-lines, enigo::Axis::Vertical).map_err(|err| format!("could not scroll: {err}"))
    }

    fn text(&mut self, text: &str) -> Result<(), String> {
        use enigo::Keyboard;
        self.enigo()?.text(text).map_err(|err| format!("could not type: {err}"))
    }
}

/// Instant commands through Pilot's input layer (`ComputerHost::instant`).
pub struct PilotSink(pub crate::computer::ComputerHost);

impl InstantSink for PilotSink {
    fn key(&mut self, combo: &KeyCombo, down: bool) -> Result<(), String> {
        use crate::computer::InstantInput;
        self.0.instant(if down { InstantInput::KeyDown(combo) } else { InstantInput::KeyUp(combo) })
    }
    fn click(&mut self, button: MouseButton, count: u8) -> Result<(), String> {
        let button = match button {
            MouseButton::Left => "left",
            MouseButton::Right => "right",
            MouseButton::Middle => "middle",
        };
        self.0.instant(crate::computer::InstantInput::Click { button, count })
    }
    fn scroll(&mut self, lines: i32) -> Result<(), String> {
        // Pilot's dy is positive downwards; ours is positive upwards.
        self.0.instant(crate::computer::InstantInput::Scroll { dx: 0, dy: -lines })
    }
    fn text(&mut self, text: &str) -> Result<(), String> {
        self.0.instant(crate::computer::InstantInput::Text(text))
    }
}

/// Records what would have been pressed, for tests and `serika voice transcribe --dry-run`.
#[derive(Default, Clone)]
pub struct RecordingSink {
    pub log: Arc<Mutex<Vec<String>>>,
}

impl InstantSink for RecordingSink {
    fn key(&mut self, combo: &KeyCombo, down: bool) -> Result<(), String> {
        self.log.lock().unwrap_or_else(|e| e.into_inner()).push(format!("{} {}", if down { "down" } else { "up" }, combo.label()));
        Ok(())
    }
    fn click(&mut self, button: MouseButton, count: u8) -> Result<(), String> {
        self.log.lock().unwrap_or_else(|e| e.into_inner()).push(format!("click {button:?} x{count}"));
        Ok(())
    }
    fn scroll(&mut self, lines: i32) -> Result<(), String> {
        self.log.lock().unwrap_or_else(|e| e.into_inner()).push(format!("scroll {lines}"));
        Ok(())
    }
    fn text(&mut self, text: &str) -> Result<(), String> {
        self.log.lock().unwrap_or_else(|e| e.into_inner()).push(format!("text {text}"));
        Ok(())
    }
}

/// Name of the program in front, for per-app bindings ("eldenring", "chrome").
pub fn foreground_app() -> Option<String> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION};
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
        // SAFETY: handles are checked and closed; the buffer outlives the call.
        unsafe {
            let hwnd = GetForegroundWindow();
            if hwnd.is_null() {
                return None;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid == 0 {
                return None;
            }
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if process.is_null() {
                return None;
            }
            let mut buf = [0u16; 1024];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(process, 0, buf.as_mut_ptr(), &mut len);
            CloseHandle(process);
            if ok == 0 {
                return None;
            }
            let path = PathBuf::from(String::from_utf16_lossy(&buf[..len as usize]));
            path.file_stem().map(|s| s.to_string_lossy().to_lowercase())
        }
    }
    #[cfg(not(windows))]
    {
        crate::computer::foreground_process().map(|name| name.to_lowercase())
    }
}

enum InputMsg {
    Act { action: InstantAction, label: String, utterance: u64 },
    ReleaseAll,
}

/// The thread that presses keys, so a tap's short hold never delays listening.
fn spawn_input(
    mut sink: Box<dyn InstantSink>,
    clock: Instant,
    listener: Listener,
    stop_pilot: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
) -> (Sender<InputMsg>, std::thread::JoinHandle<()>) {
    let (tx, rx) = mpsc::channel::<InputMsg>();
    let handle = std::thread::Builder::new()
        .name("serika-voice-input".into())
        .spawn(move || {
            let mut held: Vec<KeyCombo> = Vec::new();
            while let Ok(msg) = rx.recv() {
                match msg {
                    InputMsg::ReleaseAll => {
                        for combo in held.drain(..).rev() {
                            let _ = sink.key(&combo, false);
                        }
                    }
                    InputMsg::Act { action, mut label, utterance } => {
                        let at = clock.elapsed().as_secs_f64() * 1000.0;
                        let result = match &action {
                            InstantAction::Tap(combo) => sink.key(combo, true).and_then(|_| {
                                // Games read the keyboard once a frame: keep it down for two.
                                std::thread::sleep(Duration::from_millis(35));
                                sink.key(combo, false)
                            }),
                            InstantAction::Hold(combo) => {
                                if held.contains(combo) {
                                    Ok(())
                                } else {
                                    held.push(combo.clone());
                                    sink.key(combo, true)
                                }
                            }
                            InstantAction::Release => {
                                if held.is_empty() {
                                    let stopped = stop_pilot.as_ref().map(|f| f()).unwrap_or(false);
                                    if stopped {
                                        label = "Stopped Pilot".into();
                                    }
                                    Ok(())
                                } else {
                                    let mut result = Ok(());
                                    for combo in held.drain(..).rev() {
                                        if let Err(err) = sink.key(&combo, false) {
                                            result = Err(err);
                                        }
                                    }
                                    label = "Released".into();
                                    result
                                }
                            }
                            InstantAction::Click { button, count } => sink.click(*button, *count),
                            InstantAction::Scroll(lines) => sink.scroll(*lines),
                            InstantAction::Text(text) => sink.text(text),
                        };
                        let mut event = json!({"kind": "instant", "label": label, "atMs": at.round(), "utterance": utterance, "held": held.len()});
                        if let Err(err) = result {
                            event["error"] = json!(err);
                        }
                        listener(event);
                    }
                }
            }
            for combo in held.drain(..).rev() {
                let _ = sink.key(&combo, false);
            }
        })
        .expect("spawn voice input thread");
    (tx, handle)
}

// =============================================================================================
// Microphone
// =============================================================================================

/// A chunk of 16 kHz mono audio and the wall time (ms since the session clock) of its end.
pub struct Chunk {
    pub samples: Vec<f32>,
    pub at_ms: f64,
}

pub struct MicHandle {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    pub device: String,
    pub rate: u32,
    pub channels: u16,
}

impl MicHandle {
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for MicHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Explain a capture error in words a person can act on.
pub fn mic_error(err: &cpal::Error) -> String {
    use cpal::ErrorKind;
    let detail = err.to_string();
    let denied = err.kind() == ErrorKind::PermissionDenied
        || detail.contains("0x80070005")
        || detail.to_ascii_lowercase().contains("access is denied")
        || detail.to_ascii_lowercase().contains("access denied");
    if denied {
        return if cfg!(windows) {
            "Windows is blocking the microphone. Open Settings › Privacy & security › Microphone and turn on \"Let desktop apps access your microphone\".".into()
        } else if cfg!(target_os = "macos") {
            "macOS is blocking the microphone. Open System Settings › Privacy & Security › Microphone and turn on Serika Code.".into()
        } else {
            "The system refused the microphone. Check that your user may use audio devices (the audio group) and that no other program holds it.".into()
        };
    }
    match err.kind() {
        ErrorKind::DeviceNotAvailable => "The microphone is not available. Is it plugged in?".into(),
        ErrorKind::DeviceBusy => "Another program is using the microphone exclusively.".into(),
        ErrorKind::HostUnavailable => "No sound system was found (on Linux, PipeWire, PulseAudio or ALSA).".into(),
        _ => format!("The microphone could not be opened: {detail}"),
    }
}

pub const PRIVACY_URL: &str = if cfg!(windows) {
    "ms-settings:privacy-microphone"
} else if cfg!(target_os = "macos") {
    "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone"
} else {
    ""
};

fn device_name(device: &cpal::Device) -> String {
    use cpal::traits::DeviceTrait;
    device.description().map(|d| d.name().to_string()).unwrap_or_else(|_| "Microphone".into())
}

/// Input devices: (name, is the default).
pub fn devices() -> Result<Vec<(String, bool)>, String> {
    use cpal::traits::HostTrait;
    let host = cpal::default_host();
    let default = host.default_input_device().map(|d| device_name(&d));
    let list = host.input_devices().map_err(|err| mic_error(&err))?;
    let mut out: Vec<(String, bool)> = Vec::new();
    for d in list {
        let name = device_name(&d);
        if !out.iter().any(|(n, _)| n == &name) {
            let is_default = Some(&name) == default.as_ref();
            out.push((name, is_default));
        }
    }
    Ok(out)
}

fn find_device(name: &str) -> Result<cpal::Device, String> {
    use cpal::traits::HostTrait;
    let host = cpal::default_host();
    if !name.is_empty() {
        if let Ok(list) = host.input_devices() {
            for d in list {
                if device_name(&d) == name {
                    return Ok(d);
                }
            }
        }
    }
    host.default_input_device().ok_or_else(|| "No microphone was found.".to_string())
}

/// Open the microphone on its own thread. Chunks of 16 kHz mono go to `tx`.
pub fn open_mic(name: &str, clock: Instant, tx: SyncSender<Chunk>) -> Result<MicHandle, String> {
    let name = name.to_string();
    let stop = Arc::new(AtomicBool::new(false));
    let (ready_tx, ready_rx) = mpsc::channel::<Result<(String, u32, u16), String>>();
    let thread_stop = stop.clone();
    let thread = std::thread::Builder::new()
        .name("serika-voice-mic".into())
        .spawn(move || {
            use cpal::traits::{DeviceTrait, StreamTrait};
            let opened = (|| -> Result<(cpal::Stream, String, u32, u16), String> {
                let device = find_device(&name)?;
                let label = device_name(&device);
                let supported = device.default_input_config().map_err(|err| mic_error(&err))?;
                let rate = supported.sample_rate();
                let channels = supported.channels();
                let format = supported.sample_format();
                let config = supported.config();
                let resampler = Arc::new(Mutex::new(Resampler::new(rate, SAMPLE_RATE)));
                let make_sink = |resampler: Arc<Mutex<Resampler>>, tx: SyncSender<Chunk>| {
                    move |mono: Vec<f32>| {
                        let mut out = Vec::with_capacity(mono.len() * SAMPLE_RATE as usize / rate as usize + 2);
                        resampler.lock().unwrap_or_else(|e| e.into_inner()).process(&mono, &mut out);
                        if !out.is_empty() {
                            // A full queue means the worker is far behind; drop rather than block
                            // the audio thread.
                            let _ = tx.try_send(Chunk { samples: out, at_ms: clock.elapsed().as_secs_f64() * 1000.0 });
                        }
                    }
                };
                let ch = channels.max(1) as usize;
                let on_error = |err: cpal::Error| tracing::warn!("microphone: {err}");
                macro_rules! build {
                    ($t:ty, $conv:expr) => {{
                        let push = make_sink(resampler.clone(), tx.clone());
                        device.build_input_stream::<$t, _, _>(
                            config.clone(),
                            move |data: &[$t], _| {
                                let mono: Vec<f32> = data.chunks(ch).map(|f| f.iter().map(|s| $conv(*s)).sum::<f32>() / ch as f32).collect();
                                push(mono);
                            },
                            on_error,
                            Some(Duration::from_secs(3)),
                        )
                    }};
                }
                let stream = match format {
                    cpal::SampleFormat::F32 => build!(f32, |s: f32| s),
                    cpal::SampleFormat::I16 => build!(i16, |s: i16| s as f32 / 32768.0),
                    cpal::SampleFormat::I32 => build!(i32, |s: i32| s as f32 / 2_147_483_648.0),
                    cpal::SampleFormat::U16 => build!(u16, |s: u16| (s as f32 - 32768.0) / 32768.0),
                    cpal::SampleFormat::U8 => build!(u8, |s: u8| (s as f32 - 128.0) / 128.0),
                    cpal::SampleFormat::F64 => build!(f64, |s: f64| s as f32),
                    other => return Err(format!("The microphone uses a sample format Serika cannot read ({other:?}).")),
                }
                .map_err(|err| mic_error(&err))?;
                stream.play().map_err(|err| mic_error(&err))?;
                Ok((stream, label, rate, channels))
            })();
            match opened {
                Ok((stream, label, rate, channels)) => {
                    let _ = ready_tx.send(Ok((label, rate, channels)));
                    while !thread_stop.load(Ordering::SeqCst) {
                        std::thread::sleep(Duration::from_millis(15));
                    }
                    drop(stream);
                }
                Err(err) => {
                    let _ = ready_tx.send(Err(err));
                }
            }
        })
        .map_err(|err| err.to_string())?;
    match ready_rx.recv_timeout(Duration::from_secs(6)) {
        Ok(Ok((device, rate, channels))) => Ok(MicHandle { stop, thread: Some(thread), device, rate, channels }),
        Ok(Err(err)) => {
            let _ = thread.join();
            Err(err)
        }
        Err(_) => {
            stop.store(true, Ordering::SeqCst);
            Err("The microphone did not answer.".into())
        }
    }
}

/// Open the microphone for at most `ms` (capped at one second), measure the level and throw
/// the audio away. For the Settings "Test microphone" button.
pub fn mic_test(device: &str, ms: u64) -> Result<Value, String> {
    let ms = ms.clamp(100, 1000);
    let clock = Instant::now();
    let (tx, rx) = mpsc::sync_channel::<Chunk>(256);
    let mic = open_mic(device, clock, tx)?;
    let (name, rate, channels) = (mic.device.clone(), mic.rate, mic.channels);
    let deadline = Instant::now() + Duration::from_millis(ms);
    let mut peak_db = -100.0f32;
    let mut samples = 0usize;
    let mut zeros = true;
    while Instant::now() < deadline {
        if let Ok(chunk) = rx.recv_timeout(Duration::from_millis(50)) {
            for frame in chunk.samples.chunks(FRAME) {
                peak_db = peak_db.max(frame_db(frame));
            }
            zeros &= chunk.samples.iter().all(|s| *s == 0.0);
            samples += chunk.samples.len();
            // The audio is dropped here.
        }
    }
    mic.stop();
    Ok(json!({
        "device": name,
        "rate": rate,
        "channels": channels,
        "ms": samples as u64 * 1000 / SAMPLE_RATE as u64,
        "peakDb": (peak_db * 10.0).round() / 10.0,
        "level": meter(peak_db),
        "silent": zeros && samples > 0,
    }))
}

/// Read a WAV file (PCM 8/16/24/32-bit or float) as 16 kHz mono.
pub fn read_wav(path: &Path) -> Result<Vec<f32>, String> {
    let data = std::fs::read(path).map_err(|err| format!("{}: {err}", path.display()))?;
    if data.len() < 12 || &data[0..4] != b"RIFF" || &data[8..12] != b"WAVE" {
        return Err(format!("{} is not a WAV file", path.display()));
    }
    let (mut format, mut channels, mut rate, mut bits) = (0u16, 0u16, 0u32, 0u16);
    let mut pos = 12;
    let mut samples: Option<&[u8]> = None;
    while pos + 8 <= data.len() {
        let id = &data[pos..pos + 4];
        let size = u32::from_le_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]]) as usize;
        let body = &data[pos + 8..(pos + 8 + size).min(data.len())];
        if id == b"fmt " && body.len() >= 16 {
            format = u16::from_le_bytes([body[0], body[1]]);
            channels = u16::from_le_bytes([body[2], body[3]]);
            rate = u32::from_le_bytes([body[4], body[5], body[6], body[7]]);
            bits = u16::from_le_bytes([body[14], body[15]]);
            if format == 0xFFFE && body.len() >= 26 {
                format = u16::from_le_bytes([body[24], body[25]]);
            }
        } else if id == b"data" {
            samples = Some(body);
        }
        pos += 8 + size + (size & 1);
    }
    let body = samples.ok_or("the WAV file has no audio")?;
    if channels == 0 || rate == 0 {
        return Err("the WAV file has no format".into());
    }
    let width = (bits / 8) as usize;
    let frame = width * channels as usize;
    if width == 0 || frame == 0 {
        return Err("unsupported WAV sample size".into());
    }
    let read = |b: &[u8]| -> f32 {
        match (format, bits) {
            (3, 32) => f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            (1, 8) => (b[0] as f32 - 128.0) / 128.0,
            (1, 16) => i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0,
            (1, 24) => (i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8) as f32 / 8_388_608.0,
            (1, 32) => i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32 / 2_147_483_648.0,
            _ => 0.0,
        }
    };
    if !matches!((format, bits), (3, 32) | (1, 8) | (1, 16) | (1, 24) | (1, 32)) {
        return Err(format!("unsupported WAV format {format} with {bits} bits"));
    }
    let mono: Vec<f32> = body
        .chunks_exact(frame)
        .map(|f| f.chunks_exact(width).map(read).sum::<f32>() / channels as f32)
        .collect();
    let mut out = Vec::with_capacity(mono.len() * SAMPLE_RATE as usize / rate as usize + 1);
    let mut resampler = Resampler::new(rate, SAMPLE_RATE);
    resampler.process(&mono, &mut out);
    resampler.process(&vec![0.0; resampler.lookahead() + 64], &mut out);
    if rate != SAMPLE_RATE {
        out.truncate((mono.len() as f64 * SAMPLE_RATE as f64 / rate as f64).round() as usize);
    }
    Ok(out)
}

// =============================================================================================
// The listening session
// =============================================================================================

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Options {
    pub model: String,
    pub language: String,
    /// Microphone name; empty is the system default.
    pub device: String,
    pub end_silence_ms: u32,
    /// Instant commands on (Pilot is on, or game mode).
    pub instant: bool,
    /// Every word is a command; nothing goes to the model.
    pub game: bool,
    /// None: the defaults.
    pub bindings: Option<Vec<Binding>>,
    /// "Hey Serika": stay asleep (nothing shown, nothing sent, no instant commands) until the
    /// wake phrase is heard; the phrase after it, and follow-ups for a few seconds, go through.
    pub wake: bool,
    /// A folder with another sherpa-onnx model to use instead (command line only).
    #[serde(skip)]
    pub model_dir: Option<PathBuf>,
    /// A folder with a non-streaming transducer that re-reads each phrase (command line only).
    #[serde(skip)]
    pub final_dir: Option<PathBuf>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            model: "en".into(),
            language: String::new(),
            device: String::new(),
            end_silence_ms: 700,
            instant: false,
            game: false,
            bindings: None,
            wake: false,
            model_dir: None,
            final_dir: None,
        }
    }
}

impl Options {
    /// Pause after a command before it fires: short in game mode (react at once), longer
    /// otherwise, so a command word that starts a sentence does not fire.
    fn commit_ms(&self) -> u32 {
        if self.game { 120 } else { 260 }
    }

    /// Pause that ends an utterance. Game mode ends it at the first short pause: commands are
    /// single words, and ending (with silence padded in) is what makes the engine give out
    /// the last word at once instead of a few hundred milliseconds later.
    fn end_silence(&self) -> u32 {
        if self.game { 140 } else { self.end_silence_ms.clamp(300, 3000) }
    }
}

enum Control {
    Stop { flush: bool },
    Configure(Options),
    /// What Serika is saying aloud now (None: quiet). Echo of it is not sent, and talking over
    /// it is a barge-in.
    Speaking(Option<String>),
    /// Stay awake (no wake phrase needed) for this long: after a spoken reply, for a follow-up.
    Awake(u32),
}

struct Session {
    control: Sender<Control>,
    mic: Option<MicHandle>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Session {
    fn stop(mut self, flush: bool) {
        if let Some(mic) = self.mic.take() {
            mic.stop();
        }
        let _ = self.control.send(Control::Stop { flush });
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

type Loader = Box<dyn FnOnce() -> Result<Arc<Model>, String> + Send>;

fn ms(clock: Instant) -> f64 {
    (clock.elapsed().as_secs_f64() * 1000.0).round()
}

/// Audio kept after the last voiced frame for the accurate pass, so a soft final consonant
/// (below the detector's threshold) is still in it.
const TAIL: usize = SAMPLE_RATE as usize * 3 / 10;

/// A phrase that ended, on its way out: the streaming text, what instant commands used of it,
/// its timing and its audio (with the pre-roll before speech started).
struct FinalJob {
    utterance: u64,
    text: String,
    /// Words of `text` that instant commands used.
    consumed: usize,
    commands: usize,
    game: bool,
    /// Wall ms (session clock) where speech started and ended, and of the first partial.
    start: f64,
    end: f64,
    first_partial: Option<f64>,
    audio: Vec<f32>,
    /// Re-read the audio with the accurate model. Not for game mode, nor for phrases that were
    /// commands: those already fired, and their text is not sent anywhere.
    reread: bool,
    /// Wake-word mode: the phrase was a request after "hey Serika" (which is cut from it).
    wake: bool,
    /// Words of `text` that were the wake phrase.
    wake_words: usize,
}

fn final_event(job: &FinalJob, text: &str, at: f64) -> Value {
    let all = words(text);
    let rest = if job.game {
        String::new()
    } else if job.consumed == 0 {
        text.to_string()
    } else {
        capitalize(&all[job.consumed.min(all.len())..].iter().map(|w| w.raw.as_str()).collect::<Vec<_>>().join(" "))
    };
    let command = if rest.is_empty() { None } else { classify_utterance(&rest) };
    json!({
        "kind": "final",
        "utterance": job.utterance,
        "text": text,
        "rest": rest,
        "command": command,
        "commands": job.commands,
        "game": job.game,
        "atMs": at,
        "speechStartMs": job.start.round(),
        "speechEndMs": job.end.round(),
        "latencyMs": (at - job.end).round(),
        "firstPartialMs": job.first_partial.map(|p| (p - job.start).round()),
    })
}

/// Finish a phrase: with an accurate model, re-read its audio and let that text replace the
/// streaming one; then send the final event (and write the audio when SERIKA_VOICE_DUMP asks).
fn deliver(job: FinalJob, accurate: Option<&Model>, clock: Instant, listener: &Listener) {
    let mut text = job.text.clone();
    let mut pass = None;
    if let (Some(model), true) = (accurate, job.reread) {
        let started = Instant::now();
        text = tidy(&model.transcribe(&job.audio));
        pass = Some(started.elapsed().as_secs_f64() * 1000.0);
    }
    let heard = text.clone();
    if job.wake {
        // The request is what follows "hey Serika". The accurate pass usually writes the name
        // more cleanly than the streaming text; if it is not found there, drop as many words.
        text = after_wake(&text).unwrap_or_else(|| text.split_whitespace().skip(job.wake_words).collect::<Vec<_>>().join(" "));
    }
    let mut event = final_event(&job, &text, ms(clock));
    if job.wake {
        event["wake"] = json!(true);
        event["heard"] = json!(heard);
        let rest = event["rest"].as_str().unwrap_or_default().to_string();
        event["computer"] = json!(needs_computer(&rest));
    }
    if let Some(cost) = pass {
        event["streamingText"] = json!(job.text);
        event["finalPassMs"] = json!(cost.round());
        event["finalPassAudioMs"] = json!((job.audio.len() as f64 * 1000.0 / SAMPLE_RATE as f64).round());
    }
    if let Some(dir) = dump_dir() {
        dump_phrase(dir, &job, &event);
    }
    listener(event);
}

/// SERIKA_VOICE_DUMP=<folder>: every phrase's 16 kHz audio is written there as a WAV file (with
/// its text next to it), for looking into recognition problems. Off unless set.
fn dump_dir() -> Option<&'static Path> {
    static DIR: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let dir = PathBuf::from(std::env::var_os("SERIKA_VOICE_DUMP").filter(|v| !v.is_empty())?);
        match std::fs::create_dir_all(&dir) {
            Ok(()) => {
                tracing::warn!("voice: SERIKA_VOICE_DUMP is set; phrases are written to {}", dir.display());
                Some(dir)
            }
            Err(err) => {
                tracing::warn!("voice: SERIKA_VOICE_DUMP {}: {err}", dir.display());
                None
            }
        }
    })
    .as_deref()
}

fn dump_phrase(dir: &Path, job: &FinalJob, event: &Value) {
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    let base = dir.join(format!("phrase-{stamp}-{:04}", job.utterance));
    if let Err(err) = write_wav(&base.with_extension("wav"), &job.audio) {
        tracing::warn!("voice: could not write {}: {err}", base.display());
        return;
    }
    let _ = std::fs::write(base.with_extension("json"), serde_json::to_string_pretty(event).unwrap_or_default());
}

/// Write 16 kHz mono samples as a 16-bit PCM WAV file.
pub fn write_wav(path: &Path, samples: &[f32]) -> std::io::Result<()> {
    let bytes = (samples.len() * 2) as u32;
    let mut data = Vec::with_capacity(44 + samples.len() * 2);
    data.extend(b"RIFF");
    data.extend((36 + bytes).to_le_bytes());
    data.extend(b"WAVEfmt ");
    data.extend(16u32.to_le_bytes());
    data.extend(1u16.to_le_bytes());
    data.extend(1u16.to_le_bytes());
    data.extend(SAMPLE_RATE.to_le_bytes());
    data.extend((SAMPLE_RATE * 2).to_le_bytes());
    data.extend(2u16.to_le_bytes());
    data.extend(16u16.to_le_bytes());
    data.extend(b"data");
    data.extend(bytes.to_le_bytes());
    for s in samples {
        data.extend(((s.clamp(-1.0, 1.0) * 32767.0).round() as i16).to_le_bytes());
    }
    std::fs::write(path, data)
}

/// The accurate pass runs on its own thread: the streaming model keeps listening (and instant
/// commands keep firing) while a phrase is re-read. Every final goes through it, so they stay
/// in order. It loads its model itself, so a session starts listening at once.
struct Finalizer {
    tx: Sender<FinalJob>,
    thread: std::thread::JoinHandle<()>,
}

fn spawn_finalizer(load: Loader, clock: Instant, listener: Listener) -> Finalizer {
    let (tx, rx) = mpsc::channel::<FinalJob>();
    let thread = std::thread::Builder::new()
        .name("serika-voice-final".into())
        .spawn(move || {
            let model = match load() {
                Ok(model) => Some(model),
                Err(err) => {
                    listener(json!({"kind": "warning", "code": "accurate", "message": format!("The accurate model did not load, so the fast model's text is used: {err}")}));
                    None
                }
            };
            while let Ok(job) = rx.recv() {
                deliver(job, model.as_deref(), clock, &listener);
            }
        })
        .expect("spawn voice final-pass thread");
    Finalizer { tx, thread }
}

/// Light clean-up of the 16 kHz signal before anything listens to it.
struct FrontEnd {
    /// High-pass at 80 Hz: DC offset, desk rumble and hum go before the detector and the models.
    hpf: Option<Biquad>,
    /// A slow automatic gain that lifts quiet microphones.
    agc: Option<Agc>,
}

impl FrontEnd {
    /// Both on; SERIKA_VOICE_FRONTEND=nohpf,noagc turns them off (for comparisons).
    fn new() -> Self {
        let flags = std::env::var("SERIKA_VOICE_FRONTEND").unwrap_or_default();
        Self {
            hpf: (!flags.contains("nohpf")).then(|| Biquad::highpass(80.0, SAMPLE_RATE as f32)),
            agc: (!flags.contains("noagc")).then(Agc::default),
        }
    }

    fn process(&mut self, samples: &mut [f32]) {
        if let Some(hpf) = self.hpf.as_mut() {
            hpf.process(samples);
        }
    }

    fn frame(&mut self, frame: &mut [f32]) {
        if let Some(agc) = self.agc.as_mut() {
            agc.process(frame);
        }
    }
}

/// A second-order IIR section (RBJ cookbook), direct form I.
#[derive(Clone, Copy)]
struct Biquad {
    b: [f32; 3],
    a: [f32; 2],
    x: [f32; 2],
    y: [f32; 2],
}

impl Biquad {
    fn highpass(freq: f32, rate: f32) -> Self {
        let w = 2.0 * std::f32::consts::PI * freq / rate;
        let alpha = w.sin() / (2.0 * std::f32::consts::FRAC_1_SQRT_2);
        let cos = w.cos();
        let a0 = 1.0 + alpha;
        let b = [(1.0 + cos) / 2.0 / a0, -(1.0 + cos) / a0, (1.0 + cos) / 2.0 / a0];
        let a = [-2.0 * cos / a0, (1.0 - alpha) / a0];
        Self { b, a, x: [0.0; 2], y: [0.0; 2] }
    }

    fn process(&mut self, samples: &mut [f32]) {
        for s in samples {
            let x = *s;
            let y = self.b[0] * x + self.b[1] * self.x[0] + self.b[2] * self.x[1] - self.a[0] * self.y[0] - self.a[1] * self.y[1];
            self.x = [x, self.x[0]];
            self.y = [y, self.y[0]];
            *s = y;
        }
    }
}

/// Automatic gain for quiet microphones: follows the level of speech (not of silence), and
/// raises it towards -26 dBFS by at most +20 dB, slowly, never lowering a loud voice and never
/// lifting the room noise above -50 dBFS.
struct Agc {
    gain_db: f32,
    speech_db: Option<f32>,
    floor_db: f32,
}

impl Default for Agc {
    fn default() -> Self {
        Self { gain_db: 0.0, speech_db: None, floor_db: -70.0 }
    }
}

impl Agc {
    const TARGET_DB: f32 = -26.0;
    const MAX_DB: f32 = 20.0;
    const NOISE_CEILING_DB: f32 = -50.0;

    fn process(&mut self, frame: &mut [f32]) {
        let db = frame_db(frame);
        if db < self.floor_db {
            self.floor_db = self.floor_db * 0.7 + db * 0.3;
        } else {
            self.floor_db += 0.05;
        }
        if db > self.floor_db + 10.0 {
            self.speech_db = Some(match self.speech_db {
                Some(level) => level * 0.97 + db * 0.03,
                None => db,
            });
        }
        let want = match self.speech_db {
            Some(level) => (Self::TARGET_DB - level).clamp(0.0, Self::MAX_DB).min((Self::NOISE_CEILING_DB - self.floor_db).max(0.0)),
            None => 0.0,
        };
        let from = self.gain_db;
        self.gain_db += (want - from).clamp(-0.5, 0.25);
        let peak = frame.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        let limit = if peak > 0.0 { 20.0 * (0.98 / peak).log10() } else { Self::MAX_DB };
        self.gain_db = self.gain_db.min(limit);
        let (g0, g1) = (10f32.powf(from.min(limit) / 20.0), 10f32.powf(self.gain_db / 20.0));
        let n = frame.len().max(1) as f32;
        for (i, s) in frame.iter_mut().enumerate() {
            *s *= g0 + (g1 - g0) * (i as f32 / n);
        }
    }
}

struct Worker {
    model: Option<Arc<Model>>,
    decoder: Option<Box<dyn Decoder>>,
    /// The current utterance's audio from the pre-roll on: for the early check of short
    /// commands, and for the accurate pass.
    utt_audio: Vec<f32>,
    /// The detector's frame index of `utt_audio[0]`.
    utt_first_frame: u64,
    finalizer: Option<Finalizer>,
    front: FrontEnd,
    options: Options,
    matcher: Matcher,
    clock: Instant,
    listener: Listener,
    input: Sender<InputMsg>,
    vad: Vad,
    frame: Vec<f32>,
    preroll: VecDeque<f32>,
    utterance: u64,
    state: MatchState,
    partial: String,
    committed_seen: bool,
    first_partial: Option<f64>,
    /// Wall ms (session clock) of audio sample 0.
    origin: Option<f64>,
    level_tick: u32,
    smoothed: f32,
    zero_ms: f64,
    warned_silent: bool,
    live: bool,
    app: Option<String>,
    /// Wake-word mode: this utterance is a request (the wake phrase was heard, or it came in the
    /// follow-up window).
    awake: bool,
    wake_words: usize,
    /// Session ms until which no wake phrase is needed (0: none).
    follow_until: f64,
    /// What Serika is saying aloud, and whether this utterance has interrupted it.
    spoken: Option<String>,
    heard_over: Option<String>,
    barged: bool,
}

impl Worker {
    fn emit(&self, value: Value) {
        (self.listener)(value)
    }

    fn compile(options: &Options) -> Matcher {
        let bindings = options.bindings.clone().unwrap_or_else(default_bindings);
        Matcher::new(&bindings, options.game).0
    }

    fn instant_on(&self) -> bool {
        (self.options.instant || self.options.game) && !self.asleep()
    }

    /// Wake-word mode and the wake phrase has not been heard in this utterance.
    fn asleep(&self) -> bool {
        self.options.wake && !self.options.game && !self.awake
    }

    fn set_speaking(&mut self, text: Option<String>) {
        if text.is_some() && self.vad.in_speech() && self.heard_over.is_none() {
            self.heard_over = text.clone();
        }
        self.spoken = text;
    }

    fn set_awake(&mut self, ms_awake: u32) {
        if !self.options.wake {
            return;
        }
        self.follow_until = ms(self.clock) + ms_awake as f64;
        self.emit(json!({"kind": "wake", "on": true, "follow": true}));
    }

    /// The partial text while Serika talks: a barge-in when it is not her own voice coming back.
    fn check_barge(&mut self) {
        if self.barged || self.asleep() {
            return;
        }
        let Some(spoken) = self.heard_over.as_deref() else { return };
        if is_barge_in(&self.partial, spoken) {
            self.barged = true;
            self.emit(json!({"kind": "barge", "utterance": self.utterance}));
        }
    }

    fn configure(&mut self, options: Options) {
        self.vad.cfg.end_silence_ms = options.end_silence();
        self.matcher = Self::compile(&options);
        self.options = options;
    }

    fn wall(&self, audio_ms: f64) -> f64 {
        self.origin.unwrap_or(0.0) + audio_ms
    }

    fn chunk(&mut self, chunk: Chunk) {
        if self.origin.is_none() {
            self.origin = Some(chunk.at_ms - chunk.samples.len() as f64 * 1000.0 / SAMPLE_RATE as f64);
        }
        let mut samples = chunk.samples;
        self.front.process(&mut samples);
        for s in samples {
            self.frame.push(s);
            if self.frame.len() == FRAME {
                let frame = std::mem::replace(&mut self.frame, Vec::with_capacity(FRAME));
                self.on_frame(frame);
            }
        }
    }

    fn on_frame(&mut self, mut frame: Vec<f32>) {
        // The silence warning looks at what the microphone sent, before any gain.
        let all_zero = frame.iter().all(|s| *s == 0.0);
        self.front.frame(&mut frame);
        let (event, db, _voiced) = self.vad.push(&frame);
        let m = meter(db);
        self.smoothed = if m > self.smoothed { m } else { self.smoothed * 0.8 + m * 0.2 };
        self.level_tick += 1;
        // Asleep in wake-word mode, the meter is only a sign of life: a few times a second.
        let every = if self.asleep() && !self.vad.in_speech() { 25 } else { 3 };
        if self.options.wake && self.follow_until > 0.0 && !self.vad.in_speech() && ms(self.clock) > self.follow_until {
            self.follow_until = 0.0;
            self.emit(json!({"kind": "wake", "on": false}));
        }
        if self.level_tick % every == 0 {
            self.emit(json!({"kind": "level", "level": (self.smoothed * 100.0).round() / 100.0, "speaking": self.vad.in_speech()}));
        }
        if self.live && !self.warned_silent {
            if all_zero {
                self.zero_ms += Vad::frame_ms() as f64;
            } else {
                self.zero_ms = 0.0;
            }
            if self.zero_ms >= 2500.0 {
                self.warned_silent = true;
                let text = if cfg!(target_os = "macos") {
                    "The microphone sends only silence. macOS may be blocking it: System Settings › Privacy & Security › Microphone."
                } else if cfg!(windows) {
                    "The microphone sends only silence. Check that it is not muted, and Settings › Privacy & security › Microphone."
                } else {
                    "The microphone sends only silence. Check that it is not muted."
                };
                self.emit(json!({"kind": "warning", "code": "silent", "message": text, "url": PRIVACY_URL}));
            }
        }
        if let VadEvent::Start { .. } = event {
            self.utterance += 1;
            self.awake = self.options.wake && ms(self.clock) < self.follow_until;
            self.wake_words = 0;
            self.heard_over = self.spoken.clone();
            self.barged = false;
            self.state = MatchState::default();
            self.partial.clear();
            self.committed_seen = false;
            self.first_partial = None;
            self.app = if self.instant_on() { foreground_app() } else { None };
            let pre: Vec<f32> = self.preroll.drain(..).collect();
            if let Some(d) = self.decoder.as_mut() {
                d.accept(&pre);
            }
            // This frame is the newest the detector has seen; the pre-roll is the frames before.
            self.utt_first_frame = self.vad.frames().saturating_sub(1 + (pre.len() / FRAME) as u64);
            self.utt_audio = pre;
            self.emit(json!({"kind": "speech", "on": true, "utterance": self.utterance}));
        }
        let speaking = self.vad.in_speech() || matches!(event, VadEvent::End { .. });
        if !speaking {
            self.preroll.extend(frame.iter().copied());
            while self.preroll.len() > PREROLL {
                self.preroll.pop_front();
            }
            return;
        }
        let Some(decoder) = self.decoder.as_mut() else { return };
        decoder.accept(&frame);
        self.utt_audio.extend_from_slice(&frame);
        if let Some(text) = decoder.partial() {
            let text = tidy(&text);
            if !text.is_empty() && self.first_partial.is_none() {
                self.first_partial = Some(ms(self.clock));
            }
            if text != self.partial {
                self.partial = text;
                if self.asleep() {
                    if let Some(n) = wake_phrase(&words(&self.partial)) {
                        self.awake = true;
                        self.wake_words = n;
                        self.emit(json!({"kind": "wake", "on": true, "utterance": self.utterance}));
                    }
                }
                if !self.asleep() {
                    self.emit(json!({"kind": "partial", "utterance": self.utterance, "text": self.partial, "atMs": ms(self.clock)}));
                    self.check_barge();
                    let committed = self.vad.silence_ms() >= self.options.commit_ms();
                    self.instant(committed, false);
                }
            }
        }
        if self.vad.in_speech() {
            let committed = self.vad.silence_ms() >= self.options.commit_ms();
            if committed && !self.committed_seen {
                self.committed_seen = true;
                self.instant(true, false);
                if self.probe() {
                    return;
                }
            } else if !committed {
                self.committed_seen = false;
            }
        }
        match event {
            VadEvent::End { last_voiced } => {
                let flush = self.options.game;
                self.finish(flush, last_voiced)
            }
            _ => {
                let endpoint = self.decoder.as_mut().map(|d| d.endpoint()).unwrap_or(false);
                if endpoint {
                    if let Some(last_voiced) = self.vad.force_end() {
                        self.finish(false, last_voiced);
                    }
                }
            }
        }
    }

    fn instant(&mut self, committed: bool, last: bool) {
        if !self.instant_on() {
            return;
        }
        let all = words(&self.partial);
        for fired in self.matcher.step(&all, committed, last, &mut self.state, self.app.as_deref()) {
            let _ = self.input.send(InputMsg::Act { action: fired.action, label: fired.label, utterance: self.utterance });
        }
    }

    /// With instant commands on (outside game mode), a short pause after a short utterance:
    /// decode it once more with silence padded in, which makes the engine give out its last
    /// word now. When that is nothing but commands, they fire and the utterance ends here.
    fn probe(&mut self) -> bool {
        // The partial may lag behind and have called this a sentence; the probe decides.
        if !self.options.instant || self.options.game || self.state.fired > 0 || self.asleep() {
            return false;
        }
        if self.utt_audio.len() > SAMPLE_RATE as usize * 5 / 2 {
            return false;
        }
        let Some(model) = self.model.clone() else { return false };
        let mut probe = model.decoder();
        if !probe.streaming() {
            return false;
        }
        probe.accept(&self.utt_audio);
        let text = tidy(&probe.finish(true));
        let all = words(&text);
        if all.is_empty() {
            return false;
        }
        let mut state = MatchState::default();
        let fired = self.matcher.step(&all, true, true, &mut state, self.app.as_deref());
        if state.text || fired.is_empty() || state.consumed < all.len() {
            return false;
        }
        for f in fired {
            let _ = self.input.send(InputMsg::Act { action: f.action, label: f.label, utterance: self.utterance });
        }
        let Some(last_voiced) = self.vad.force_end() else { return false };
        if let Some(d) = self.decoder.as_mut() {
            d.finish(false); // the probe's text stands; start the next utterance clean
        }
        self.state = state;
        self.complete(text, last_voiced);
        true
    }

    fn finish(&mut self, flush: bool, last_voiced: u64) {
        let Some(decoder) = self.decoder.as_mut() else { return };
        let text = tidy(&decoder.finish(flush));
        self.complete(text, last_voiced);
    }

    /// The phrase's audio for the accurate pass: from the pre-roll to a little after the last
    /// voiced frame (the pause that ended it is left out).
    fn phrase_audio(&mut self, last_voiced: u64) -> Vec<f32> {
        let mut audio = std::mem::take(&mut self.utt_audio);
        let voiced = (last_voiced + 1).saturating_sub(self.utt_first_frame) as usize * FRAME;
        audio.truncate(voiced + TAIL);
        audio
    }

    /// The phrase is nothing but command words (or "stop", "send it"). The streaming model hears
    /// those better than the accurate one, which is made for sentences and, given one short
    /// word without context, guesses ("up" became "optum" in tests).
    fn only_commands(&self, text: &str) -> bool {
        if classify_utterance(text).is_some() {
            return true;
        }
        let all = words(text);
        if all.is_empty() {
            return false;
        }
        let mut state = MatchState::default();
        self.matcher.step(&all, true, true, &mut state, self.app.as_deref());
        !state.text && state.consumed == all.len()
    }

    fn complete(&mut self, text: String, last_voiced: u64) {
        let audio = self.phrase_audio(last_voiced);
        let wake = self.options.wake && !self.options.game;
        if wake && !self.awake {
            // A model without partials (Whisper) is checked once the phrase is complete.
            match wake_phrase(&words(&text)) {
                Some(n) => {
                    self.awake = true;
                    self.wake_words = n;
                    self.emit(json!({"kind": "wake", "on": true, "utterance": self.utterance}));
                }
                _ => {
                    // Not for Serika: dropped here, nothing is shown or sent.
                    self.partial.clear();
                    self.state = MatchState::default();
                    return;
                }
            }
        }
        // Her own voice coming back through the microphone is not a message.
        if !self.barged {
            if let Some(spoken) = self.heard_over.take() {
                if is_echo(&text, &spoken) {
                    self.partial.clear();
                    self.state = MatchState::default();
                    return;
                }
            }
        }
        if wake {
            self.follow_until = 0.0;
            self.awake = false;
            // "Hey Serika" on its own: the request is the next phrase, without the name again.
            if after_wake(&text).is_some_and(|rest| rest.is_empty()) {
                self.partial.clear();
                self.state = MatchState::default();
                self.set_awake(6000);
                return;
            }
        }
        self.partial = text.clone();
        self.instant(true, true);
        let frame_ms = Vad::frame_ms() as f64;
        // One short word ("yes", "go") gives the accurate model no context to work with; the
        // streaming model hears those as well or better. Re-read everything longer, and a short
        // phrase the streaming model heard nothing in.
        let voiced_ms = (last_voiced + 1).saturating_sub(self.vad.speech_start_frame()) as f64 * frame_ms;
        let one_short_word = voiced_ms < 1000.0 && words(&text).len() == 1;
        let reread = self.finalizer.is_some()
            && !self.options.game
            && self.state.consumed == 0
            && audio.len() >= SAMPLE_RATE as usize / 4
            && !one_short_word
            && !self.only_commands(&text);
        let job = FinalJob {
            utterance: self.utterance,
            consumed: self.state.consumed,
            commands: self.state.fired,
            game: self.options.game,
            start: self.wall(self.vad.speech_start_frame() as f64 * frame_ms),
            end: self.wall((last_voiced + 1) as f64 * frame_ms),
            first_partial: self.first_partial,
            reread,
            wake,
            wake_words: self.wake_words,
            audio,
            text,
        };
        match &self.finalizer {
            Some(f) => {
                let _ = f.tx.send(job);
            }
            None => deliver(job, None, self.clock, &self.listener),
        }
        self.partial.clear();
        self.state = MatchState::default();
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_worker(
    load: Loader,
    accurate: Option<Loader>,
    options: Options,
    clock: Instant,
    listener: Listener,
    sink: Box<dyn InstantSink>,
    stop_pilot: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    audio: Receiver<Chunk>,
    control: Receiver<Control>,
    live: bool,
) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("serika-voice".into())
        .spawn(move || {
            let (input, input_thread) = spawn_input(sink, clock, listener.clone(), stop_pilot);
            let mut worker = Worker {
                model: None,
                utt_audio: Vec::new(),
                utt_first_frame: 0,
                finalizer: None,
                front: FrontEnd::new(),
                decoder: None,
                matcher: Worker::compile(&options),
                vad: Vad::new(VadConfig { end_silence_ms: options.end_silence(), ..Default::default() }),
                options,
                clock,
                listener: listener.clone(),
                input,
                frame: Vec::with_capacity(FRAME),
                preroll: VecDeque::with_capacity(PREROLL + FRAME),
                utterance: 0,
                state: MatchState::default(),
                partial: String::new(),
                committed_seen: false,
                first_partial: None,
                origin: None,
                level_tick: 0,
                smoothed: 0.0,
                zero_ms: 0.0,
                warned_silent: false,
                live,
                app: None,
                awake: false,
                wake_words: 0,
                follow_until: 0.0,
                spoken: None,
                heard_over: None,
                barged: false,
            };
            worker.emit(json!({"kind": "state", "listening": true, "loading": true, "model": worker.options.model}));
            let loaded_at = Instant::now();
            match load() {
                Ok(model) => {
                    worker.decoder = Some(model.decoder());
                    worker.model = Some(model);
                }
                Err(err) => {
                    worker.emit(json!({"kind": "error", "message": err}));
                    worker.emit(json!({"kind": "state", "listening": false, "loading": false}));
                    return;
                }
            }
            worker.finalizer = accurate.map(|load| spawn_finalizer(load, clock, listener.clone()));
            worker.emit(json!({"kind": "state", "listening": true, "loading": false, "model": worker.options.model, "loadMs": loaded_at.elapsed().as_millis() as u64}));
            let mut flush = None;
            loop {
                while let Ok(msg) = control.try_recv() {
                    match msg {
                        Control::Stop { flush: f } => flush = Some(f),
                        Control::Configure(next) => worker.configure(next),
                        Control::Speaking(text) => worker.set_speaking(text),
                        Control::Awake(ms) => worker.set_awake(ms),
                    }
                }
                if flush.is_some() {
                    while let Ok(chunk) = audio.try_recv() {
                        worker.chunk(chunk);
                    }
                    break;
                }
                match audio.recv_timeout(Duration::from_millis(25)) {
                    Ok(chunk) => worker.chunk(chunk),
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => flush = Some(true),
                }
            }
            if let Some(last_voiced) = worker.vad.force_end() {
                worker.finish(flush.unwrap_or(true), last_voiced);
            }
            let _ = worker.input.send(InputMsg::ReleaseAll);
            let Worker { input, finalizer, .. } = worker;
            drop(input);
            // The last phrase may still be re-read; its text arrives before "stopped".
            if let Some(Finalizer { tx, thread }) = finalizer {
                drop(tx);
                let _ = thread.join();
            }
            let _ = input_thread.join();
            listener(json!({"kind": "state", "listening": false, "loading": false}));
        })
        .expect("spawn voice worker")
}

// =============================================================================================
// VoiceHost: what the app and the CLI use
// =============================================================================================

/// The cache key of a loaded model (Whisper is loaded per language).
fn model_key(spec: &ModelSpec, language: &str) -> String {
    if spec.kind == ModelKind::Whisper {
        format!("{}:{language}", spec.id)
    } else {
        spec.id.to_string()
    }
}

/// The model that listens for `id`, and the accurate model that re-reads each phrase (if any).
fn plan(id: &str) -> Result<(&'static ModelSpec, Option<&'static ModelSpec>), String> {
    let spec = model_spec(id).ok_or_else(|| format!("unknown voice model \"{id}\""))?;
    match spec.live {
        Some(live) => Ok((model_spec(live).ok_or_else(|| format!("unknown voice model \"{live}\""))?, Some(spec))),
        None => Ok((spec, None)),
    }
}

fn keys(live: &ModelSpec, accurate: Option<&ModelSpec>, language: &str) -> Vec<String> {
    std::iter::once(live).chain(accurate).map(|m| model_key(m, language)).collect()
}

struct HostInner {
    data_dir: PathBuf,
    listener: Mutex<Option<Listener>>,
    api: Mutex<Option<Arc<Api>>>,
    models: Mutex<Vec<(String, Arc<Model>)>>,
    session: Mutex<Option<Session>>,
    installing: Mutex<Option<(String, CancellationToken)>>,
    stop_pilot: Mutex<Option<Arc<dyn Fn() -> bool + Send + Sync>>>,
    computer: Mutex<Option<crate::computer::ComputerHost>>,
}

#[derive(Clone)]
pub struct VoiceHost {
    inner: Arc<HostInner>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl VoiceHost {
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            inner: Arc::new(HostInner {
                data_dir,
                listener: Mutex::new(None),
                api: Mutex::new(None),
                models: Mutex::new(Vec::new()),
                session: Mutex::new(None),
                installing: Mutex::new(None),
                stop_pilot: Mutex::new(None),
                computer: Mutex::new(None),
            }),
        }
    }

    pub fn set_listener(&self, listener: Listener) {
        *lock(&self.inner.listener) = Some(listener);
    }

    /// What "stop" does when no key is held: stop Pilot. Returns whether it stopped something.
    pub fn set_stop_pilot(&self, stop: Arc<dyn Fn() -> bool + Send + Sync>) {
        *lock(&self.inner.stop_pilot) = Some(stop);
    }

    /// Pilot's computer host, for the input layer once it offers instant input.
    pub fn set_computer(&self, computer: crate::computer::ComputerHost) {
        *lock(&self.inner.computer) = Some(computer);
    }

    fn listener(&self) -> Listener {
        lock(&self.inner.listener).clone().unwrap_or_else(|| Arc::new(|_| {}))
    }

    pub fn data_dir(&self) -> &Path {
        &self.inner.data_dir
    }

    pub fn listening(&self) -> bool {
        lock(&self.inner.session).is_some()
    }

    pub fn status(&self) -> Value {
        let data = &self.inner.data_dir;
        let engine = engine_asset();
        let installing = lock(&self.inner.installing).as_ref().map(|(id, _)| id.clone()).unwrap_or_default();
        let loaded: Vec<String> = lock(&self.inner.models).iter().map(|(k, _)| k.clone()).collect();
        let api_version = lock(&self.inner.api).as_ref().map(|a| a.version()).unwrap_or_default();
        json!({
            "supported": engine.is_some(),
            "engine": {
                "version": ENGINE_VERSION,
                "loadedVersion": api_version,
                "installed": engine_installed(data),
                "size": engine.map(|e| e.size).unwrap_or(0),
            },
            "models": MODELS.iter().map(|m| json!({
                "id": m.id,
                "label": m.label,
                "description": m.description,
                // Text appears while you speak (from this model or the live one it works with).
                "streaming": m.kind == ModelKind::Streaming || m.live.is_some(),
                "live": m.live,
                "recommended": m.recommended,
                "languages": m.languages,
                "size": model_size(m.id),
                "installed": model_ready(data, m.id) && engine_installed(data),
                "downloadSize": download_size(data, m.id),
            })).collect::<Vec<_>>(),
            "defaultModel": default_model(data),
            "languages": LANGUAGES.iter().map(|(code, name)| json!({"code": code, "name": name})).collect::<Vec<_>>(),
            "listening": self.listening(),
            "installing": installing,
            "loaded": loaded,
            "dir": voice_dir(data),
            "defaultBindings": default_bindings(),
            "privacyUrl": PRIVACY_URL,
        })
    }

    fn api(&self) -> Result<Arc<Api>, String> {
        let mut api = lock(&self.inner.api);
        if let Some(api) = api.as_ref() {
            return Ok(api.clone());
        }
        if !engine_installed(&self.inner.data_dir) {
            return Err("The speech engine is not downloaded yet.".into());
        }
        let loaded = Arc::new(Api::load(&engine_dir(&self.inner.data_dir))?);
        tracing::info!("voice: sherpa-onnx {} loaded", loaded.version());
        *api = Some(loaded.clone());
        Ok(loaded)
    }

    fn model(&self, spec: &ModelSpec, language: &str, end_silence_ms: u32) -> Result<Arc<Model>, String> {
        let key = model_key(spec, language);
        if let Some((_, m)) = lock(&self.inner.models).iter().find(|(k, _)| *k == key) {
            return Ok(m.clone());
        }
        if !model_installed(&self.inner.data_dir, spec.id) {
            return Err(format!("The {} voice model is not downloaded yet.", spec.label));
        }
        let api = self.api()?;
        let started = Instant::now();
        let model = Arc::new(Model::load(api, &ModelPaths::installed(&self.inner.data_dir, spec), language, end_silence_ms as f32 / 1000.0)?);
        tracing::info!("voice: model {key} loaded in {} ms", started.elapsed().as_millis());
        let mut models = lock(&self.inner.models);
        if !models.iter().any(|(k, _)| *k == key) {
            models.push((key, model.clone()));
        }
        Ok(model)
    }

    /// Unload models the chosen one does not use (they are large); the rest stay warm.
    fn keep_only(&self, keys: &[String]) {
        lock(&self.inner.models).retain(|(k, _)| keys.contains(k));
    }

    /// Load the models in the background so the first words are not delayed.
    pub fn warm(&self, id: &str, language: &str) {
        if !model_ready(&self.inner.data_dir, id) || !engine_installed(&self.inner.data_dir) {
            return;
        }
        let Ok((live, accurate)) = plan(id) else { return };
        self.keep_only(&keys(live, accurate, language));
        let host = self.clone();
        let language = language.to_string();
        std::thread::spawn(move || {
            let _ = host.model(live, &language, 700);
            if let Some(accurate) = accurate {
                let _ = host.model(accurate, &language, 700);
            }
        });
    }

    /// Loaders for the live model and the accurate one (if the chosen model has one).
    fn loaders(&self, options: &Options) -> Result<(Loader, Option<Loader>), String> {
        let (live, accurate) = plan(&options.model)?;
        self.keep_only(&keys(live, accurate, &options.language));
        let (language, end) = (options.language.clone(), options.end_silence_ms);
        let host = self.clone();
        let lang = language.clone();
        let live_loader: Loader = Box::new(move || host.model(live, &lang, end));
        let accurate_loader = accurate.map(|spec| {
            let host = self.clone();
            Box::new(move || host.model(spec, &language, end)) as Loader
        });
        Ok((live_loader, accurate_loader))
    }

    fn check_ready(&self, options: &Options) -> Result<(), String> {
        let spec = model_spec(&options.model).ok_or_else(|| format!("unknown voice model \"{}\"", options.model))?;
        if engine_asset().is_none() {
            return Err("Voice control has no speech engine for this kind of computer.".into());
        }
        if !engine_installed(&self.inner.data_dir) || !model_ready(&self.inner.data_dir, spec.id) {
            return Err(format!("Download the {} voice model first (Settings › Voice).", spec.label));
        }
        Ok(())
    }

    /// Start listening to the microphone.
    pub fn start(&self, options: Options) -> Result<Value, String> {
        self.start_with(options, None)
    }

    /// Start listening; instant commands go to `sink` instead of the real input layer.
    pub fn start_with(&self, options: Options, sink: Option<Box<dyn InstantSink>>) -> Result<Value, String> {
        self.stop(false);
        self.check_ready(&options)?;
        let (live, accurate) = self.loaders(&options)?;
        let clock = Instant::now();
        let (tx, rx) = mpsc::sync_channel::<Chunk>(4096);
        let mic = open_mic(&options.device, clock, tx)?;
        let reply = json!({"device": mic.device, "rate": mic.rate, "channels": mic.channels});
        let (control_tx, control_rx) = mpsc::channel();
        let sink = sink.unwrap_or_else(|| make_sink(lock(&self.inner.computer).as_ref()));
        let stop_pilot = lock(&self.inner.stop_pilot).clone();
        let worker = spawn_worker(live, accurate, options, clock, self.listener(), sink, stop_pilot, rx, control_rx, true);
        *lock(&self.inner.session) = Some(Session { control: control_tx, mic: Some(mic), worker: Some(worker) });
        Ok(reply)
    }

    /// Stop listening. With `flush`, what was being said is finished and sent.
    pub fn stop(&self, flush: bool) {
        let session = lock(&self.inner.session).take();
        if let Some(session) = session {
            session.stop(flush);
        }
    }

    /// Tell the listening session what Serika is saying aloud (None when she stops), so her own
    /// voice coming back is not sent, and talking over her interrupts her.
    pub fn set_speaking(&self, text: Option<String>) {
        if let Some(session) = lock(&self.inner.session).as_ref() {
            let _ = session.control.send(Control::Speaking(text));
        }
    }

    /// Wake-word mode: listen without the wake phrase for `ms` (a follow-up after a reply).
    pub fn awake(&self, ms: u32) {
        if let Some(session) = lock(&self.inner.session).as_ref() {
            let _ = session.control.send(Control::Awake(ms.min(60_000)));
        }
    }

    /// Change instant commands, game mode or bindings while listening.
    pub fn configure(&self, options: Options) {
        if let Some(session) = lock(&self.inner.session).as_ref() {
            let _ = session.control.send(Control::Configure(options));
        }
    }

    /// Run 16 kHz samples through the same pipeline, paced like a microphone when `realtime`.
    /// Blocks until the audio (and a little silence after it) is processed. The models are
    /// loaded first, so the timings are those of a warm session.
    pub fn run_samples(&self, options: Options, samples: Vec<f32>, realtime: bool, sink: Box<dyn InstantSink>) -> Result<(), String> {
        let (live_spec, accurate_spec) = plan(&options.model)?;
        let end = options.end_silence_ms;
        let live = match &options.model_dir {
            Some(dir) => Arc::new(Model::load(self.api()?, &ModelPaths::guess(dir, false)?, &options.language, end as f32 / 1000.0)?),
            None => {
                self.check_ready(&options)?;
                self.model(live_spec, &options.language, end)?
            }
        };
        let accurate = match (&options.final_dir, accurate_spec) {
            (Some(dir), _) => Some(Arc::new(Model::load(self.api()?, &ModelPaths::guess(dir, true)?, &options.language, end as f32 / 1000.0)?)),
            (None, Some(spec)) => Some(self.model(spec, &options.language, end)?),
            (None, None) => None,
        };
        let clock = Instant::now();
        let (tx, rx) = mpsc::sync_channel::<Chunk>(1 << 16);
        let (_control_tx, control_rx) = mpsc::channel();
        let stop_pilot = lock(&self.inner.stop_pilot).clone();
        let accurate = accurate.map(|m| Box::new(move || Ok(m)) as Loader);
        let worker = spawn_worker(Box::new(move || Ok(live)), accurate, options, clock, self.listener(), sink, stop_pilot, rx, control_rx, false);
        let mut all = samples;
        all.extend(std::iter::repeat(0.0).take(SAMPLE_RATE as usize * 6 / 5));
        let step = SAMPLE_RATE as usize / 100; // 10 ms, like a microphone callback
        for (i, piece) in all.chunks(step).enumerate() {
            let end_ms = ((i + 1) * step) as f64 * 1000.0 / SAMPLE_RATE as f64;
            if realtime {
                let due = clock + Duration::from_secs_f64(end_ms / 1000.0);
                let now = Instant::now();
                if due > now {
                    std::thread::sleep(due - now);
                }
            }
            let at_ms = if realtime { clock.elapsed().as_secs_f64() * 1000.0 } else { end_ms };
            if tx.send(Chunk { samples: piece.to_vec(), at_ms }).is_err() {
                break;
            }
        }
        drop(tx);
        worker.join().map_err(|_| "the voice worker stopped".to_string())
    }

    /// Download the engine (if needed) and a model, reporting progress as `download` events.
    pub async fn install(&self, id: &str) -> Result<(), String> {
        let cancel = CancellationToken::new();
        {
            let mut installing = lock(&self.inner.installing);
            if let Some((other, _)) = installing.as_ref() {
                return Err(format!("Already downloading {other}."));
            }
            *installing = Some((id.to_string(), cancel.clone()));
        }
        let listener = self.listener();
        let model = id.to_string();
        let last = Arc::new(Mutex::new(Instant::now() - Duration::from_secs(1)));
        let progress: Arc<dyn Fn(u64, u64) + Send + Sync> = Arc::new(move |done, total| {
            let mut last = lock(&last);
            if done < total && last.elapsed() < Duration::from_millis(150) {
                return;
            }
            *last = Instant::now();
            listener(json!({"kind": "download", "model": model, "done": done, "total": total}));
        });
        let result = install(&self.inner.data_dir, id, &cancel, progress).await;
        *lock(&self.inner.installing) = None;
        let listener = self.listener();
        match &result {
            Ok(()) => listener(json!({"kind": "download", "model": id, "finished": true})),
            Err(err) => listener(json!({"kind": "download", "model": id, "error": err})),
        }
        result
    }

    pub fn cancel_install(&self) {
        if let Some((_, cancel)) = lock(&self.inner.installing).as_ref() {
            cancel.cancel();
        }
    }

    /// Delete downloads ("all", "engine" or a model id). Unloads the engine first.
    pub fn remove(&self, what: &str) -> Result<(), String> {
        self.stop(false);
        lock(&self.inner.models).clear();
        if what == "all" || what == "engine" {
            *lock(&self.inner.api) = None;
        }
        remove(&self.inner.data_dir, what)
    }
}

impl Drop for HostInner {
    fn drop(&mut self) {
        if let Some(session) = self.session.get_mut().ok().and_then(|s| s.take()) {
            session.stop(false);
        }
    }
}

// =============================================================================================
// Tests
// =============================================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wake_phrase_hears_the_name_as_the_models_spell_it() {
        for heard in ["hey serika open chrome", "Hey Sarika, open Chrome", "Hayserica opened the download's fold", "heyserika", "HEY SERICA OPEN CHROME", "okay serika what time is it",
                      "hey sir rika open chrome", "serika open chrome", "um hey serika", "hi sereka", "hey erica open chrome"] {
            assert!(wake_phrase(&words(heard)).is_some(), "{heard}");
        }
        for heard in ["erica called me", "hey there", "open chrome", "series of tests", "hey eric", "america is big", "say rick"] {
            assert!(wake_phrase(&words(heard)).is_none(), "{heard}");
        }
        assert_eq!(wake_phrase(&words("hey serika open chrome")), Some(2));
        assert_eq!(wake_phrase(&words("hey sir rika open chrome")), Some(3));
        assert_eq!(wake_phrase(&words("Hayserica opened the folder")), Some(1));
        assert_eq!(after_wake("Hey Serika, open the downloads folder").as_deref(), Some("Open the downloads folder"));
        assert_eq!(after_wake("hey serika").as_deref(), Some(""));
        assert_eq!(after_wake("open the downloads folder"), None);
    }

    #[test]
    fn needs_computer_tells_tasks_from_questions() {
        for task in ["Open Chrome and go to youtube.com", "open the downloads folder", "Can you open Spotify", "play some music on Spotify",
                     "close this window", "scroll down", "turn up the volume", "go to github.com", "what is on my screen", "take a screenshot"] {
            assert!(needs_computer(task), "{task}");
        }
        for chat in ["what is a window function in SQL", "explain this error", "write a haiku about autumn", "how do I reverse a list in rust",
                     "tell me a joke", "", "thanks"] {
            assert!(!needs_computer(chat), "{chat}");
        }
    }

    #[test]
    fn her_own_voice_is_echo_and_talking_over_her_is_a_barge_in() {
        let spoken = "Sure. I opened Chrome and the downloads page is up now.";
        assert!(is_echo("I opened chrome and the downloads", spoken));
        assert!(!is_barge_in("I opened chrome and the downloads", spoken));
        assert!(is_barge_in("no wait open firefox instead", spoken));
        assert!(!is_echo("no wait open firefox instead", spoken));
        assert!(is_barge_in("stop", spoken));
        assert!(!is_barge_in("chrome", spoken));
        assert!(!is_barge_in("", spoken));
    }

    fn tone(ms: u32, amp: f32) -> Vec<f32> {
        let n = (SAMPLE_RATE * ms / 1000) as usize;
        (0..n).map(|i| amp * (i as f32 * 2.0 * std::f32::consts::PI * 220.0 / SAMPLE_RATE as f32).sin()).collect()
    }

    fn noise(ms: u32, amp: f32, seed: &mut u32) -> Vec<f32> {
        let n = (SAMPLE_RATE * ms / 1000) as usize;
        (0..n)
            .map(|_| {
                *seed ^= *seed << 13;
                *seed ^= *seed >> 17;
                *seed ^= *seed << 5;
                (*seed as f32 / u32::MAX as f32 * 2.0 - 1.0) * amp
            })
            .collect()
    }

    fn run_vad(vad: &mut Vad, audio: &[f32]) -> Vec<(usize, VadEvent)> {
        audio
            .chunks(FRAME)
            .enumerate()
            .filter_map(|(i, f)| match vad.push(f).0 {
                VadEvent::None => None,
                e => Some((i, e)),
            })
            .collect()
    }

    #[test]
    fn vad_finds_speech_and_the_pause_after_it() {
        let mut audio = vec![0.0; 16_000];
        audio.extend(tone(600, 0.1));
        audio.extend(vec![0.0; 16_000]);
        let mut vad = Vad::new(VadConfig::default());
        let events = run_vad(&mut vad, &audio);
        assert_eq!(events.len(), 2, "{events:?}");
        match events[0] {
            (i, VadEvent::Start { frame }) => {
                assert_eq!(frame, 50, "speech starts at 1 s");
                assert_eq!(i, 51, "after two voiced frames");
            }
            other => panic!("{other:?}"),
        }
        match events[1] {
            (i, VadEvent::End { last_voiced }) => {
                assert_eq!(last_voiced, 79, "last voiced frame is the end of the tone");
                assert_eq!(i as u64, last_voiced + 35, "ends after 700 ms of silence");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn vad_ignores_clicks_and_follows_the_noise_floor() {
        let mut seed = 7u32;
        let mut audio = noise(2000, 0.005, &mut seed); // about -50 dBFS of fan noise
        let mut click = vec![0.0; FRAME];
        click[10] = 0.9;
        audio.extend(click);
        audio.extend(noise(1000, 0.005, &mut seed));
        let mut vad = Vad::new(VadConfig::default());
        assert!(run_vad(&mut vad, &audio).is_empty(), "noise and a one-frame click are not speech");
        assert!(vad.floor_db() > -56.0 && vad.floor_db() < -45.0, "floor {}", vad.floor_db());
        let mut speech = noise(300, 0.005, &mut seed);
        for (s, t) in speech.iter_mut().zip(tone(300, 0.15)) {
            *s += t;
        }
        let events = run_vad(&mut vad, &speech);
        assert!(matches!(events.first(), Some((_, VadEvent::Start { .. }))), "{events:?}");
    }

    #[test]
    fn vad_ends_long_utterances_and_can_be_cut() {
        let mut vad = Vad::new(VadConfig { max_utterance_ms: 1000, ..Default::default() });
        let events = run_vad(&mut vad, &tone(1500, 0.1));
        assert!(matches!(events.get(1), Some((49, VadEvent::End { .. }))), "{events:?}");
        let mut vad = Vad::new(VadConfig::default());
        run_vad(&mut vad, &tone(300, 0.1));
        assert!(vad.in_speech());
        assert!(vad.force_end().is_some());
        assert!(!vad.in_speech());
        assert!(vad.force_end().is_none());
    }

    #[test]
    fn silence_after_the_last_word_is_measured() {
        let mut vad = Vad::new(VadConfig::default());
        let mut audio = tone(300, 0.1);
        audio.extend(vec![0.0; 3200]); // 200 ms
        run_vad(&mut vad, &audio);
        assert!(vad.in_speech());
        assert_eq!(vad.silence_ms(), 200);
    }

    #[test]
    fn resampler_keeps_length_and_tone() {
        let rate = 48_000;
        let input: Vec<f32> = (0..rate).map(|i| (i as f32 * 2.0 * std::f32::consts::PI * 440.0 / rate as f32).sin() * 0.5).collect();
        let mut r = Resampler::new(rate, SAMPLE_RATE);
        let mut out = Vec::new();
        for piece in input.chunks(480) {
            r.process(piece, &mut out);
        }
        // The filter holds back about a millisecond until it has seen what follows.
        assert!((out.len() as i64 - 16_000).abs() < 30, "{}", out.len());
        r.process(&vec![0.0; r.lookahead()], &mut out);
        assert!((out.len() as i64 - 16_000).abs() < 10, "{}", out.len());
        let out = &out[..16_000.min(out.len()) - 20];
        let rms = (out.iter().map(|s| s * s).sum::<f32>() / out.len() as f32).sqrt();
        assert!((rms - 0.5 / 2f32.sqrt()).abs() < 0.03, "rms {rms}");
        let mut up = Resampler::new(8_000, SAMPLE_RATE);
        let mut out = Vec::new();
        up.process(&vec![0.25; 8000], &mut out);
        assert!((out.len() as i64 - 16_000).abs() < 40, "{}", out.len());
        // Away from the edges (where the filter sees the zeros before the start) the level holds.
        assert!(out[64..out.len() - 64].iter().all(|s| (*s - 0.25).abs() < 2e-3));
    }

    /// A tone above the new Nyquist frequency must not fold back into the speech band (the old
    /// box filter let a 10 kHz tone through at about -5 dB, as a 6 kHz alias).
    #[test]
    fn resampler_removes_what_would_alias() {
        for rate in [48_000u32, 44_100] {
            let input: Vec<f32> = (0..rate).map(|i| (i as f32 * 2.0 * std::f32::consts::PI * 10_000.0 / rate as f32).sin() * 0.5).collect();
            let mut r = Resampler::new(rate, SAMPLE_RATE);
            let mut out = Vec::new();
            r.process(&input, &mut out);
            let rms = (out[200..].iter().map(|s| s * s).sum::<f32>() / (out.len() - 200) as f32).sqrt();
            assert!(rms < 0.005, "{rate} Hz: alias rms {rms}");
            // And speech frequencies pass unchanged.
            let tone: Vec<f32> = (0..rate).map(|i| (i as f32 * 2.0 * std::f32::consts::PI * 3_000.0 / rate as f32).sin() * 0.5).collect();
            let mut r = Resampler::new(rate, SAMPLE_RATE);
            let mut out = Vec::new();
            r.process(&tone, &mut out);
            let rms = (out[200..].iter().map(|s| s * s).sum::<f32>() / (out.len() - 200) as f32).sqrt();
            assert!((rms - 0.5 / 2f32.sqrt()).abs() < 0.01, "{rate} Hz: 3 kHz rms {rms}");
        }
    }

    #[test]
    fn high_pass_removes_dc_and_hum_but_not_speech() {
        let rms = |x: &[f32]| (x.iter().map(|s| s * s).sum::<f32>() / x.len() as f32).sqrt();
        let mut f = Biquad::highpass(80.0, SAMPLE_RATE as f32);
        let mut dc = vec![0.2f32; 16_000];
        f.process(&mut dc);
        assert!(dc[8000..].iter().all(|s| s.abs() < 1e-3), "DC is gone");
        let mut f = Biquad::highpass(80.0, SAMPLE_RATE as f32);
        let mut hum: Vec<f32> = (0..16_000).map(|i| (i as f32 * 2.0 * std::f32::consts::PI * 30.0 / 16_000.0).sin() * 0.3).collect();
        f.process(&mut hum);
        assert!(rms(&hum[8000..]) < 0.3 / 2f32.sqrt() * 0.2, "30 Hz rumble is cut by over 14 dB");
        let mut f = Biquad::highpass(80.0, SAMPLE_RATE as f32);
        let mut voice: Vec<f32> = (0..16_000).map(|i| (i as f32 * 2.0 * std::f32::consts::PI * 300.0 / 16_000.0).sin() * 0.3).collect();
        f.process(&mut voice);
        assert!((rms(&voice[8000..]) - 0.3 / 2f32.sqrt()).abs() < 0.01, "300 Hz passes");
    }

    /// The structs handed to sherpa-onnx must match its C header exactly; a wrong layout either
    /// crashes or silently misconfigures the engine. The numbers come from compiling
    /// sherpa-onnx v2.0.4's c-api.h (sizeof/offsetof, 64-bit).
    #[test]
    #[cfg(target_pointer_width = "64")]
    fn c_structs_match_the_v2_0_4_header() {
        use std::mem::{offset_of, size_of};
        assert_eq!(size_of::<OnlineModelConfig>(), 144);
        assert_eq!(size_of::<OnlineRecognizerConfig>(), 280);
        assert_eq!(offset_of!(OnlineRecognizerConfig, model), 8);
        assert_eq!(offset_of!(OnlineRecognizerConfig, decoding_method), 152);
        assert_eq!(offset_of!(OnlineRecognizerConfig, hr), 256);
        assert_eq!(size_of::<OfflineModelConfig>(), 520);
        assert_eq!(size_of::<OfflineRecognizerConfig>(), 640);
        for (offset, expected) in [
            (offset_of!(OfflineModelConfig, whisper), 40),
            (offset_of!(OfflineModelConfig, tokens), 96),
            (offset_of!(OfflineModelConfig, num_threads), 104),
            (offset_of!(OfflineModelConfig, provider), 112),
            (offset_of!(OfflineModelConfig, model_type), 120),
            (offset_of!(OfflineModelConfig, telespeech_ctc), 144),
            (offset_of!(OfflineModelConfig, sense_voice), 152),
            (offset_of!(OfflineModelConfig, moonshine), 176),
            (offset_of!(OfflineModelConfig, canary), 248),
            (offset_of!(OfflineModelConfig, funasr_nano), 312),
            (offset_of!(OfflineModelConfig, qwen3_asr), 408),
            (offset_of!(OfflineModelConfig, cohere_transcribe), 472),
            (offset_of!(OfflineModelConfig, w2v_bert_ctc), 504),
            (offset_of!(OfflineModelConfig, kaldi), 512),
            (offset_of!(OfflineRecognizerConfig, model), 8),
            (offset_of!(OfflineRecognizerConfig, lm), 528),
            (offset_of!(OfflineRecognizerConfig, decoding_method), 544),
            (offset_of!(OfflineRecognizerConfig, max_active_paths), 552),
            (offset_of!(OfflineRecognizerConfig, hotwords_file), 560),
            (offset_of!(OfflineRecognizerConfig, blank_penalty), 592),
            (offset_of!(OfflineRecognizerConfig, hr), 600),
            (offset_of!(OfflineRecognizerConfig, ctc_fst_decoder), 624),
        ] {
            assert_eq!(offset, expected);
        }
    }

    /// Loads the accurate English model and transcribes its own test clip, when the engine and
    /// the model are downloaded on this computer (`serika voice install en-accurate`); without
    /// them there is nothing to check and the test passes.
    #[test]
    fn the_accurate_model_loads_and_transcribes_when_downloaded() {
        let Some(data) = dirs::data_local_dir().map(|d| d.join("serika-code")) else { return };
        if !engine_installed(&data) || !model_installed(&data, "en-accurate") {
            eprintln!("skipped: the en-accurate voice model is not downloaded");
            return;
        }
        let api = Arc::new(Api::load(&engine_dir(&data)).unwrap());
        let model = Model::load(api, &ModelPaths::installed(&data, model_spec("en-accurate").unwrap()), "", 0.7).unwrap();
        // Speech made here: a 1 s rising tone gives no words, and must not crash or hang.
        let silence = model.transcribe(&tone(1000, 0.05));
        assert!(silence.split_whitespace().count() <= 2, "{silence}");
        // A real clip, when the evaluation set is around (SERIKA_VOICE_TEST_WAV).
        if let Some(wav) = std::env::var_os("SERIKA_VOICE_TEST_WAV") {
            let text = model.transcribe(&read_wav(Path::new(&wav)).unwrap());
            eprintln!("{text}");
            assert!(!text.is_empty());
        }
    }

    #[test]
    fn stop_words_are_whole_short_utterances() {
        for text in ["stop", "Stop.", "STOP IT", "cancel", "cancel that", "Pilot, stop!", "please stop", "stop stop", "okay stop now", "abort"] {
            assert_eq!(classify_utterance(text), Some("stop"), "{text}");
        }
        for text in ["stop the music in spotify", "don't stop", "bus stop near me", "open the settings", "", "cancel my meeting tomorrow", "stopwatch"] {
            assert_eq!(classify_utterance(text), None, "{text}");
        }
        assert_eq!(classify_utterance("send it"), Some("send"));
        assert_eq!(classify_utterance("Send message."), Some("send"));
        assert_eq!(classify_utterance("send an email to bob"), None);
    }

    #[test]
    fn tidy_makes_caps_readable() {
        assert_eq!(tidy("OPEN THE SETTINGS AND TURN ON DARK MODE"), "Open the settings and turn on dark mode");
        assert_eq!(tidy("I THINK I'M DONE"), "I think I'm done");
        assert_eq!(tidy(" Hello, world. "), "Hello, world.");
        assert_eq!(tidy(""), "");
    }

    fn w(text: &str) -> Vec<Word> {
        words(text)
    }

    fn labels(f: &[Fired]) -> Vec<String> {
        f.iter().map(|f| f.label.clone()).collect()
    }

    fn matcher(game: bool) -> Matcher {
        let (m, errors) = Matcher::new(&default_bindings(), game);
        assert!(errors.is_empty(), "{errors:?}");
        m
    }

    #[test]
    fn game_mode_fires_as_soon_as_a_command_is_heard() {
        let m = matcher(true);
        let mut st = MatchState::default();
        // "left" cannot grow into a longer command: it fires before any pause.
        let fired = m.step(&w("LEFT"), false, false, &mut st, None);
        assert_eq!(labels(&fired), ["← Left"]);
        assert_eq!(fired[0].action, InstantAction::Tap(parse_combo("left").unwrap()));
        // Repeats fire each; nothing fires twice.
        let fired = m.step(&w("LEFT LEFT LEFT"), false, false, &mut st, None);
        assert_eq!(fired.len(), 2);
        assert!(m.step(&w("LEFT LEFT LEFT"), true, true, &mut st, None).is_empty());
        // Unknown words are dropped in game mode.
        let mut st = MatchState::default();
        let fired = m.step(&w("uh jump"), false, false, &mut st, None);
        assert_eq!(labels(&fired), ["Jump · Space"]);
    }

    #[test]
    fn a_word_still_being_heard_is_not_skipped() {
        let m = matcher(true);
        let mut st = MatchState::default();
        assert!(m.step(&w("Spa"), false, false, &mut st, None).is_empty());
        assert_eq!(st.consumed, 0, "\"Spa\" may still become \"Space\"");
        assert_eq!(labels(&m.step(&w("Space"), true, true, &mut st, None)), ["Space"]);
        let m = matcher(false);
        let mut st = MatchState::default();
        assert!(m.step(&w("Ri"), false, false, &mut st, None).is_empty());
        assert!(!st.text);
        assert_eq!(labels(&m.step(&w("Right"), true, false, &mut st, None)), ["→ Right"]);
    }

    #[test]
    fn right_waits_until_it_cannot_be_right_click() {
        let m = matcher(true);
        let mut st = MatchState::default();
        assert!(m.step(&w("right"), false, false, &mut st, None).is_empty(), "could still be \"right click\"");
        let fired = m.step(&w("right click"), false, false, &mut st, None);
        assert_eq!(fired[0].action, InstantAction::Click { button: MouseButton::Right, count: 1 });
        let mut st = MatchState::default();
        assert!(m.step(&w("right"), false, false, &mut st, None).is_empty());
        let fired = m.step(&w("right"), true, false, &mut st, None);
        assert_eq!(labels(&fired), ["→ Right"]);
        // "right right right": each is followed by a word that is not "click".
        let mut st = MatchState::default();
        assert_eq!(m.step(&w("right right right"), false, false, &mut st, None).len(), 2);
        assert_eq!(m.step(&w("right right right"), true, false, &mut st, None).len(), 1);
    }

    #[test]
    fn hold_press_and_type() {
        let m = matcher(true);
        let mut st = MatchState::default();
        let fired = m.step(&w("hold left"), false, false, &mut st, None);
        assert_eq!(fired[0].action, InstantAction::Hold(parse_combo("left").unwrap()));
        assert_eq!(labels(&fired), ["Hold ←"]);
        let fired = m.step(&w("hold left stop"), false, false, &mut st, None);
        assert_eq!(fired[0].action, InstantAction::Release);

        let mut st = MatchState::default();
        assert!(m.step(&w("press control"), false, false, &mut st, None).is_empty(), "waits for the key");
        assert!(m.step(&w("press control s"), true, false, &mut st, None).is_empty(), "press fires when the phrase ends");
        let fired = m.step(&w("press control s"), true, true, &mut st, None);
        assert_eq!(fired[0].action, InstantAction::Tap(parse_combo("ctrl+s").unwrap()));
        let mut st = MatchState::default();
        assert!(m.step(&w("Scroll"), true, false, &mut st, None).is_empty(), "waits for up or down");
        assert_eq!(m.step(&w("Scrolled down"), true, true, &mut st, None)[0].action, InstantAction::Scroll(-5));
        let mut st = MatchState::default();
        let fired = m.step(&w("press control ess"), true, true, &mut st, None);
        assert_eq!(fired[0].action, InstantAction::Tap(parse_combo("ctrl+s").unwrap()));
        // A short gap after "hold" does not lose it.
        let mut st = MatchState::default();
        assert!(m.step(&w("hold"), true, false, &mut st, None).is_empty());
        assert_eq!(m.step(&w("hold left"), true, true, &mut st, None)[0].action, InstantAction::Hold(parse_combo("left").unwrap()));
        let mut st = MatchState::default();
        let fired = m.step(&w("press f five"), true, true, &mut st, None);
        assert_eq!(fired[0].action, InstantAction::Tap(parse_combo("f5").unwrap()));

        let mut st = MatchState::default();
        assert!(m.step(&w("type Hello there"), true, false, &mut st, None).is_empty(), "type waits for the end");
        let fired = m.step(&w("type Hello there"), true, true, &mut st, None);
        assert_eq!(fired[0].action, InstantAction::Text("Hello there".into()));
    }

    #[test]
    fn outside_game_mode_commands_need_a_pause_and_sentences_stay_text() {
        let m = matcher(false);
        let mut st = MatchState::default();
        assert!(m.step(&w("left"), false, false, &mut st, None).is_empty(), "waits for a pause");
        assert_eq!(labels(&m.step(&w("left"), true, false, &mut st, None)), ["← Left"]);
        // A sentence that starts with a command word is text.
        let mut st = MatchState::default();
        assert!(m.step(&w("up"), false, false, &mut st, None).is_empty());
        assert!(m.step(&w("up next open the settings"), false, false, &mut st, None).is_empty());
        assert!(st.text);
        assert!(m.step(&w("up next open the settings"), true, true, &mut st, None).is_empty());
        // Commands in a row fire each.
        let mut st = MatchState::default();
        let fired = m.step(&w("down down enter"), true, true, &mut st, None);
        assert_eq!(labels(&fired), ["↓ Down", "↓ Down", "Enter"]);
        // "stop" alone releases (or stops Pilot).
        let mut st = MatchState::default();
        assert_eq!(m.step(&w("Stop."), true, true, &mut st, None)[0].action, InstantAction::Release);
    }

    #[test]
    fn app_profiles_override_and_custom_bindings_compile() {
        let mut bindings = default_bindings();
        bindings.push(Binding { app: "eldenring".into(), ..Binding::key("jump", "tap", "f") });
        bindings.push(Binding::key("run", "hold", "shift"));
        bindings.push(Binding::key("broken", "tap", "notakey"));
        let (m, errors) = Matcher::new(&bindings, true);
        assert_eq!(errors.len(), 1, "{errors:?}");
        let mut st = MatchState::default();
        assert_eq!(m.step(&w("jump"), false, false, &mut st, Some("EldenRing"))[0].action, InstantAction::Tap(parse_combo("f").unwrap()));
        let mut st = MatchState::default();
        assert_eq!(m.step(&w("jump"), false, false, &mut st, Some("notepad"))[0].action, InstantAction::Tap(parse_combo("space").unwrap()));
        let mut st = MatchState::default();
        assert_eq!(m.step(&w("run"), false, false, &mut st, None)[0].action, InstantAction::Hold(parse_combo("shift").unwrap()));
        // Bindings survive a round trip through the settings JSON.
        let json = serde_json::to_string(&bindings).unwrap();
        let back: Vec<Binding> = serde_json::from_str(&json).unwrap();
        assert_eq!(back, bindings);
    }

    #[test]
    fn mishearings_are_fixed_for_commands_only() {
        let ws = w("Write, write!");
        assert_eq!(ws[0].norm, "right");
        assert_eq!(ws[0].raw, "Write,");
        assert_eq!(spoken_key(&w("shift tab")).map(|(c, n)| (c.label(), n)), Some(("Shift+Tab".to_string(), 2)));
        assert_eq!(spoken_key(&w("page down")).map(|(c, n)| (c.label(), n)), Some(("PageDown".to_string(), 2)));
        assert!(spoken_key(&w("banana")).is_none());
    }

    #[test]
    fn instant_input_thread_holds_releases_and_stops_pilot() {
        let sink = RecordingSink::default();
        let log = sink.log.clone();
        let events = Arc::new(Mutex::new(Vec::<Value>::new()));
        let ev = events.clone();
        let stopped = Arc::new(AtomicBool::new(false));
        let st = stopped.clone();
        let (tx, handle) = spawn_input(
            Box::new(sink),
            Instant::now(),
            Arc::new(move |v| ev.lock().unwrap().push(v)),
            Some(Arc::new(move || {
                st.store(true, Ordering::SeqCst);
                true
            })),
        );
        let right = parse_combo("right").unwrap();
        tx.send(InputMsg::Act { action: InstantAction::Tap(right.clone()), label: "→ Right".into(), utterance: 1 }).unwrap();
        tx.send(InputMsg::Act { action: InstantAction::Hold(right.clone()), label: "Hold →".into(), utterance: 1 }).unwrap();
        tx.send(InputMsg::Act { action: InstantAction::Release, label: "Stop".into(), utterance: 1 }).unwrap();
        // Nothing held now: "stop" stops Pilot.
        tx.send(InputMsg::Act { action: InstantAction::Release, label: "Stop".into(), utterance: 2 }).unwrap();
        drop(tx);
        handle.join().unwrap();
        assert_eq!(*log.lock().unwrap(), ["down Right", "up Right", "down Right", "up Right"]);
        assert!(stopped.load(Ordering::SeqCst));
        let labels: Vec<String> = events.lock().unwrap().iter().map(|e| e["label"].as_str().unwrap().to_string()).collect();
        assert_eq!(labels, ["→ Right", "Hold →", "Released", "Stopped Pilot"]);
    }

    #[test]
    fn checksums_and_sizes_are_verified() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f.bin");
        std::fs::write(&path, b"hello").unwrap();
        let sum = sha256_hex(b"hello");
        assert_eq!(sum, "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824");
        assert!(verify_file(&path, &sum, 5).is_ok());
        assert!(verify_file(&path, &sum, 6).is_err());
        assert!(verify_file(&path, &sha256_hex(b"other"), 5).is_err());
        assert!(verify_file(&dir.path().join("missing"), &sum, 5).is_err());
    }

    /// Serve the same body to every request on localhost and return its URL.
    async fn serve(body: Vec<u8>) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let body = body.clone();
                tokio::spawn(async move {
                    // Read the whole request first: closing a socket with unread bytes resets the
                    // connection on Windows, and the client can lose the reply (a flaky failure).
                    let mut req = Vec::new();
                    let mut buf = [0u8; 2048];
                    while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                        match sock.read(&mut buf).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => req.extend_from_slice(&buf[..n]),
                        }
                    }
                    let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                    let _ = sock.write_all(head.as_bytes()).await;
                    let _ = sock.write_all(&body).await;
                    let _ = sock.shutdown().await;
                });
            }
        });
        format!("http://{addr}/file")
    }

    #[tokio::test]
    async fn downloads_are_checked_before_they_count() {
        let body = b"model bytes".to_vec();
        let url = serve(body.clone()).await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("sub").join("model.onnx");
        let client = reqwest::Client::new();
        let cancel = CancellationToken::new();
        let seen = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let s = seen.clone();
        let tick = move |n: u64| {
            s.fetch_add(n, Ordering::Relaxed);
        };
        download_verified(&client, &url, &dest, &sha256_hex(&body), body.len() as u64, &cancel, &tick).await.unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), body);
        assert_eq!(seen.load(Ordering::Relaxed), body.len() as u64);

        // A wrong checksum leaves nothing behind, not even the partial file.
        let bad = dir.path().join("bad.onnx");
        let err = download_verified(&client, &url, &bad, &sha256_hex(b"x"), body.len() as u64, &cancel, &|_| {}).await.unwrap_err();
        assert!(err.contains("checksum"), "{err}");
        assert!(!bad.exists() && !bad.with_extension("part").exists());
        // So does a wrong size.
        let err = download_verified(&client, &url, &bad, &sha256_hex(&body), 3, &cancel, &|_| {}).await.unwrap_err();
        assert!(err.contains("larger"), "{err}");
        assert!(!bad.exists());
        // And a cancelled download.
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        assert!(download_verified(&client, &url, &bad, &sha256_hex(&body), body.len() as u64, &cancelled, &|_| {}).await.is_err());
        assert!(!bad.exists());
    }

    #[test]
    fn engine_libraries_are_taken_from_the_archive() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("engine.tar.bz2");
        {
            let file = std::fs::File::create(&archive).unwrap();
            let enc = bzip2::write::BzEncoder::new(file, bzip2::Compression::fast());
            let mut tar = tar::Builder::new(enc);
            for (name, data) in [("pkg/lib/a.so", b"AAA".as_slice()), ("pkg/lib/b.so", b"BB"), ("pkg/bin/a.so", b"no"), ("pkg/lib/extra.so", b"skip")] {
                let mut header = tar::Header::new_gnu();
                header.set_size(data.len() as u64);
                header.set_mode(0o644);
                header.set_cksum();
                tar.append_data(&mut header, name, data).unwrap();
            }
            tar.into_inner().unwrap().finish().unwrap();
        }
        let out = dir.path().join("engine");
        extract_libs(&archive, &out, &["a.so", "b.so"]).unwrap();
        assert_eq!(std::fs::read(out.join("a.so")).unwrap(), b"AAA");
        assert_eq!(std::fs::read(out.join("b.so")).unwrap(), b"BB");
        assert!(!out.join("extra.so").exists());
        assert!(extract_libs(&archive, &out, &["a.so", "missing.so"]).unwrap_err().contains("missing.so"));
    }

    #[test]
    fn install_state_and_removal() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        assert!(!model_installed(data, "en"));
        let expected = engine_asset().map(|e| e.size).unwrap_or(0) + model_size("en");
        assert_eq!(download_size(data, "en"), expected);
        // Files of the right size plus the marker count as installed.
        let spec = model_spec("en").unwrap();
        let mdir = model_dir(data, "en");
        std::fs::create_dir_all(&mdir).unwrap();
        for f in spec.files {
            let file = std::fs::File::create(mdir.join(f.name)).unwrap();
            file.set_len(f.size).unwrap();
        }
        assert!(!model_installed(data, "en"), "no marker yet");
        std::fs::write(mdir.join(MARKER), "ok").unwrap();
        assert!(model_installed(data, "en"));
        remove(data, "en").unwrap();
        assert!(!model_installed(data, "en"));
        assert!(remove(data, "nonsense").is_err());
        remove(data, "all").unwrap();
    }

    #[test]
    fn every_pinned_download_has_a_checksum_and_size() {
        for m in MODELS {
            for f in m.files {
                assert_eq!(f.sha256.len(), 64, "{}", f.name);
                assert!(f.size > 0 && f.url.starts_with("https://huggingface.co/csukuangfj/"));
            }
            for part in m.parts.iter().filter(|p| !p.is_empty()) {
                assert!(m.files.iter().any(|f| f.name == *part), "{part}");
            }
        }
        if let Some(e) = engine_asset() {
            assert_eq!(e.sha256.len(), 64);
            assert!(e.url.starts_with("https://github.com/k2-fsa/sherpa-onnx/releases/download/v2.0.4/"));
            assert!(e.libs.contains(&e.engine_lib) && e.libs.contains(&e.runtime_lib));
        }
    }

    #[test]
    fn wav_files_are_read_as_16k_mono() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.wav");
        let rate = 22_050u32;
        let n = rate as usize; // one second, stereo PCM16
        let mut data = Vec::new();
        data.extend(b"RIFF");
        data.extend(((36 + n * 4) as u32).to_le_bytes());
        data.extend(b"WAVEfmt ");
        data.extend(16u32.to_le_bytes());
        data.extend(1u16.to_le_bytes());
        data.extend(2u16.to_le_bytes());
        data.extend(rate.to_le_bytes());
        data.extend((rate * 4).to_le_bytes());
        data.extend(4u16.to_le_bytes());
        data.extend(16u16.to_le_bytes());
        data.extend(b"data");
        data.extend(((n * 4) as u32).to_le_bytes());
        for _ in 0..n {
            data.extend(8192i16.to_le_bytes());
            data.extend(8192i16.to_le_bytes());
        }
        std::fs::write(&path, data).unwrap();
        let samples = read_wav(&path).unwrap();
        assert!((samples.len() as i64 - 16_000).abs() < 60, "{}", samples.len());
        assert!((samples[8000] - 0.25).abs() < 1e-3);
    }
}
