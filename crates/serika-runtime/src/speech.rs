//! Serika's voice: spoken replies, and the Fish Audio cloud voice.
//!
//! * **Spoken replies.** The app hands over a reply as it streams in; whole sentences are
//!   cleaned of Markdown and spoken. With a Fish Audio API key they go to Fish Audio's
//!   streaming text-to-speech (`wss://api.fish.audio/v1/tts/live`, MessagePack frames, 16-bit
//!   PCM back) and play through the default speaker; without one the system voice speaks them
//!   (Windows SAPI through PowerShell, `say` on macOS, `spd-say` / `espeak-ng` on Linux).
//! * **Phone call (Fish Audio Duplex).** Opt-in cloud audio: the microphone streams to
//!   `wss://api.fish.audio/v1/duplex/converse` (the `live-3` full-duplex model), which detects
//!   turns, transcribes them, speaks Serika's replies, and stops speaking the moment you talk
//!   over her (barge-in). Serika's own agent writes the replies; Fish only listens and speaks.
//! * **Talking over her.** While she speaks locally, the listening session (voice.rs) knows
//!   what she is saying: her own voice coming back through the microphone is not sent, and
//!   real speech over her stops her at once.
//!
//! * **Serika+.** Fish Audio is included with Serika+: without a key of their own, subscribers
//!   speak and call through serika.dev (`/api/code/voice/tts`, and `/api/code/voice/call`, a
//!   relay to the same Duplex socket), billed against their weekly allowance.
//!
//! The API key lives in the OS credential store (credentials.rs) and is never logged, printed
//! or handed back to the app. Nothing here records audio: microphone audio goes to Fish Audio
//! only during a call the user started, and is never written to disk.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use crate::voice::{self, Listener, Resampler, VoiceHost};

/// The credential-store name of the Fish Audio API key.
pub const FISH_KEY: &str = "fish-audio";
const FISH_TTS_URL: &str = "wss://api.fish.audio/v1/tts/live";
const FISH_DUPLEX_URL: &str = "wss://api.fish.audio/v1/duplex/converse";
/// The rate Fish speaks at for us (16-bit mono PCM).
const VOICE_RATE: u32 = 24_000;
/// A call with nobody talking hangs up by itself after this long (the call is billed by time).
const CALL_IDLE: Duration = Duration::from_secs(5 * 60);
/// Long answers are not read out in full.
const MAX_SPOKEN_CHARS: usize = 2500;

/// Fish Audio's Live 3 voices (Voice Library reference IDs, from docs.fish.audio). They work
/// for the Duplex call and for text-to-speech alike.
pub const FISH_VOICES: &[(&str, &str)] = &[
    ("Clara", "1c8ce946e6c847e6a3b32a88cce2a1e4"),
    ("Nora", "ea43bb2019214265a675f69fe4bcc14e"),
    ("Harper", "95df3b76803249da8b36795a55e9a535"),
    ("Brianna", "d50f7dccfb994c238f639be665dc325b"),
    ("Maddie", "90f9c20fa030430c85ddf3b6608ed1ad"),
    ("Patricia", "c4e84d4cd97b4153bcd78560460f1c61"),
    ("Owen", "a47bfeff3bc1493cb92a04c8fe4eb762"),
    ("Marco", "b905eff67d954eb7bbe0754e6e62b3ea"),
    ("Milo", "f022291776c7474eb71403c454142ba6"),
    ("Jonah", "c2bc3b0c9c7943f3a49e5b7cdb730792"),
    ("Ethan", "283c705d24334216964ff9ec67c6b987"),
    ("Tyler", "6b352181d9064977b3ec46de5cf01b39"),
];

/// Fish text-to-speech models offered in Settings.
pub const FISH_MODELS: &[(&str, &str)] = &[("s3-pro", "S3 Pro"), ("s3-pro-free", "S3 Pro (free tier, fair use)")];

/// Where people get a Fish Audio API key (Serika's referral link).
pub const FISH_SIGNUP_URL: &str = "https://fish.audio/?fpr=serika";

/// serika.dev's base URL and the signed-in session token, for Serika+ voice. `true` asks for
/// a renewed token (the server said the last one expired).
pub type SerikaAuth = Arc<dyn Fn(bool) -> futures_util::future::BoxFuture<'static, Option<(String, String)>> + Send + Sync>;

/// How a socket to Fish Audio is opened: with the user's own key, or through serika.dev
/// (Serika+), which adds its key and meters the time.
enum Route {
    Key(Zeroizing<String>),
    Serika { base: String, token: Zeroizing<String> },
}

/// Languages the Duplex call can speak.
pub const CALL_LANGUAGES: &[&str] = &["en", "zh", "ja", "es", "pt", "fr", "de", "ko"];

// =============================================================================================
// MessagePack: the few types Fish Audio's sockets use
// =============================================================================================

#[derive(Debug, Clone, PartialEq)]
pub enum Mp {
    Nil,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Bin(Vec<u8>),
    Arr(Vec<Mp>),
    Map(Vec<(String, Mp)>),
}

impl Mp {
    pub fn map(pairs: Vec<(&str, Mp)>) -> Mp {
        Mp::Map(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
    }

    pub fn str(s: impl Into<String>) -> Mp {
        Mp::Str(s.into())
    }

    pub fn get(&self, key: &str) -> Option<&Mp> {
        match self {
            Mp::Map(pairs) => pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Mp::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Mp::Int(i) => Some(*i),
            Mp::Float(f) => Some(*f as i64),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Mp::Bool(b) => Some(*b),
            _ => None,
        }
    }

    fn text(&self, key: &str) -> String {
        self.get(key).and_then(Mp::as_str).unwrap_or_default().to_string()
    }

    pub fn from_json(value: &Value) -> Mp {
        match value {
            Value::Null => Mp::Nil,
            Value::Bool(b) => Mp::Bool(*b),
            Value::Number(n) => match n.as_i64() {
                Some(i) => Mp::Int(i),
                None => Mp::Float(n.as_f64().unwrap_or(0.0)),
            },
            Value::String(s) => Mp::Str(s.clone()),
            Value::Array(a) => Mp::Arr(a.iter().map(Mp::from_json).collect()),
            Value::Object(o) => Mp::Map(o.iter().map(|(k, v)| (k.clone(), Mp::from_json(v))).collect()),
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.write(&mut out);
        out
    }

    fn write(&self, out: &mut Vec<u8>) {
        match self {
            Mp::Nil => out.push(0xc0),
            Mp::Bool(b) => out.push(if *b { 0xc3 } else { 0xc2 }),
            Mp::Int(i) => {
                let i = *i;
                if (0..128).contains(&i) {
                    out.push(i as u8);
                } else if (-32..0).contains(&i) {
                    out.push(i as i8 as u8);
                } else if i >= 0 {
                    if i <= u8::MAX as i64 {
                        out.push(0xcc);
                        out.push(i as u8);
                    } else if i <= u16::MAX as i64 {
                        out.push(0xcd);
                        out.extend((i as u16).to_be_bytes());
                    } else if i <= u32::MAX as i64 {
                        out.push(0xce);
                        out.extend((i as u32).to_be_bytes());
                    } else {
                        out.push(0xcf);
                        out.extend((i as u64).to_be_bytes());
                    }
                } else if i >= i8::MIN as i64 {
                    out.push(0xd0);
                    out.push(i as i8 as u8);
                } else if i >= i16::MIN as i64 {
                    out.push(0xd1);
                    out.extend((i as i16).to_be_bytes());
                } else if i >= i32::MIN as i64 {
                    out.push(0xd2);
                    out.extend((i as i32).to_be_bytes());
                } else {
                    out.push(0xd3);
                    out.extend(i.to_be_bytes());
                }
            }
            Mp::Float(f) => {
                out.push(0xcb);
                out.extend(f.to_be_bytes());
            }
            Mp::Str(s) => {
                let n = s.len();
                if n < 32 {
                    out.push(0xa0 | n as u8);
                } else if n <= u8::MAX as usize {
                    out.push(0xd9);
                    out.push(n as u8);
                } else if n <= u16::MAX as usize {
                    out.push(0xda);
                    out.extend((n as u16).to_be_bytes());
                } else {
                    out.push(0xdb);
                    out.extend((n as u32).to_be_bytes());
                }
                out.extend(s.as_bytes());
            }
            Mp::Bin(b) => {
                let n = b.len();
                if n <= u8::MAX as usize {
                    out.push(0xc4);
                    out.push(n as u8);
                } else if n <= u16::MAX as usize {
                    out.push(0xc5);
                    out.extend((n as u16).to_be_bytes());
                } else {
                    out.push(0xc6);
                    out.extend((n as u32).to_be_bytes());
                }
                out.extend(b);
            }
            Mp::Arr(items) => {
                let n = items.len();
                if n < 16 {
                    out.push(0x90 | n as u8);
                } else if n <= u16::MAX as usize {
                    out.push(0xdc);
                    out.extend((n as u16).to_be_bytes());
                } else {
                    out.push(0xdd);
                    out.extend((n as u32).to_be_bytes());
                }
                for item in items {
                    item.write(out);
                }
            }
            Mp::Map(pairs) => {
                let n = pairs.len();
                if n < 16 {
                    out.push(0x80 | n as u8);
                } else if n <= u16::MAX as usize {
                    out.push(0xde);
                    out.extend((n as u16).to_be_bytes());
                } else {
                    out.push(0xdf);
                    out.extend((n as u32).to_be_bytes());
                }
                for (k, v) in pairs {
                    Mp::Str(k.clone()).write(out);
                    v.write(out);
                }
            }
        }
    }

    pub fn decode(bytes: &[u8]) -> Result<Mp, String> {
        let mut at = 0;
        let value = read(bytes, &mut at, 0)?;
        Ok(value)
    }
}

fn take<'a>(bytes: &'a [u8], at: &mut usize, n: usize) -> Result<&'a [u8], String> {
    let end = at.checked_add(n).filter(|e| *e <= bytes.len()).ok_or("MessagePack frame is cut short")?;
    let out = &bytes[*at..end];
    *at = end;
    Ok(out)
}

fn be(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0u64, |acc, b| (acc << 8) | *b as u64)
}

fn read(bytes: &[u8], at: &mut usize, depth: usize) -> Result<Mp, String> {
    if depth > 32 {
        return Err("MessagePack frame is nested too deeply".into());
    }
    let tag = take(bytes, at, 1)?[0];
    let len = |at: &mut usize, n: usize| -> Result<usize, String> { Ok(be(take(bytes, at, n)?) as usize) };
    let string = |at: &mut usize, n: usize| -> Result<Mp, String> {
        Ok(Mp::Str(String::from_utf8_lossy(take(bytes, at, n)?).into_owned()))
    };
    let array = |at: &mut usize, n: usize| -> Result<Mp, String> {
        let mut items = Vec::with_capacity(n.min(1024));
        for _ in 0..n {
            items.push(read(bytes, at, depth + 1)?);
        }
        Ok(Mp::Arr(items))
    };
    let map = |at: &mut usize, n: usize| -> Result<Mp, String> {
        let mut pairs = Vec::with_capacity(n.min(1024));
        for _ in 0..n {
            let key = match read(bytes, at, depth + 1)? {
                Mp::Str(s) => s,
                Mp::Int(i) => i.to_string(),
                _ => String::new(),
            };
            pairs.push((key, read(bytes, at, depth + 1)?));
        }
        Ok(Mp::Map(pairs))
    };
    Ok(match tag {
        0x00..=0x7f => Mp::Int(tag as i64),
        0x80..=0x8f => map(at, (tag & 0x0f) as usize)?,
        0x90..=0x9f => array(at, (tag & 0x0f) as usize)?,
        0xa0..=0xbf => string(at, (tag & 0x1f) as usize)?,
        0xc0 => Mp::Nil,
        0xc2 => Mp::Bool(false),
        0xc3 => Mp::Bool(true),
        0xc4 | 0xc5 | 0xc6 => {
            let n = len(at, 1 << (tag - 0xc4))?;
            Mp::Bin(take(bytes, at, n)?.to_vec())
        }
        0xc7 | 0xc8 | 0xc9 => {
            // ext: skipped
            let n = len(at, 1 << (tag - 0xc7))?;
            take(bytes, at, n + 1)?;
            Mp::Nil
        }
        0xca => Mp::Float(f32::from_bits(be(take(bytes, at, 4)?) as u32) as f64),
        0xcb => Mp::Float(f64::from_bits(be(take(bytes, at, 8)?))),
        0xcc => Mp::Int(be(take(bytes, at, 1)?) as i64),
        0xcd => Mp::Int(be(take(bytes, at, 2)?) as i64),
        0xce => Mp::Int(be(take(bytes, at, 4)?) as i64),
        0xcf => Mp::Int(be(take(bytes, at, 8)?) as i64),
        0xd0 => Mp::Int(take(bytes, at, 1)?[0] as i8 as i64),
        0xd1 => Mp::Int(be(take(bytes, at, 2)?) as u16 as i16 as i64),
        0xd2 => Mp::Int(be(take(bytes, at, 4)?) as u32 as i32 as i64),
        0xd3 => Mp::Int(be(take(bytes, at, 8)?) as i64),
        0xd4..=0xd8 => {
            take(bytes, at, 1 + (1 << (tag - 0xd4)))?;
            Mp::Nil
        }
        0xd9 | 0xda | 0xdb => {
            let n = len(at, 1 << (tag - 0xd9))?;
            string(at, n)?
        }
        0xdc | 0xdd => {
            let n = len(at, 2 << (tag - 0xdc))?;
            array(at, n)?
        }
        0xde | 0xdf => {
            let n = len(at, 2 << (tag - 0xde))?;
            map(at, n)?
        }
        0xe0..=0xff => Mp::Int(tag as i8 as i64),
        0xc1 => return Err("MessagePack frame has an unused tag".into()),
    })
}

// =============================================================================================
// What to say: Markdown out, whole sentences only
// =============================================================================================

/// A reply as it sounds read aloud: no code blocks, links read as their text, no Markdown
/// marks or URLs, and lines ending like sentences.
pub fn speakable(text: &str) -> String {
    let mut out = String::new();
    let mut in_code = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_code = !in_code;
            continue;
        }
        if in_code || trimmed.is_empty() {
            continue;
        }
        // Tables: the separator row goes; cells are read with a pause between them.
        if trimmed.starts_with('|') && trimmed.chars().all(|c| matches!(c, '|' | '-' | ':' | ' ')) {
            continue;
        }
        let mut body = trimmed.trim_start_matches('#').trim_start_matches('>').trim_start();
        for bullet in ["- ", "* ", "+ ", "• "] {
            if let Some(rest) = body.strip_prefix(bullet) {
                body = rest;
            }
        }
        // "1. " / "2) "
        let digits = body.chars().take_while(char::is_ascii_digit).count();
        if digits > 0 && digits < 4 {
            let rest = &body[digits..];
            if let Some(rest) = rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") ")) {
                body = rest;
            }
        }
        let line = inline(body);
        let line = line.trim().trim_matches('|').trim();
        if line.is_empty() {
            continue;
        }
        let line = line.replace(" | ", ", ").replace('|', ", ");
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&line);
        if !line.ends_with(['.', '!', '?', ':', ';', '…', '。', '！', '？']) {
            out.push('.');
        }
    }
    out
}

/// Inline Markdown: links to their text, images and URLs out, emphasis and code marks out.
fn inline(text: &str) -> String {
    static LINK: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static IMAGE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static URL: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static TAG: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let image = IMAGE.get_or_init(|| regex::Regex::new(r"!\[[^\]]*\]\([^)]*\)").expect("image regex"));
    let link = LINK.get_or_init(|| regex::Regex::new(r"\[([^\]]+)\]\([^)]*\)").expect("link regex"));
    let url = URL.get_or_init(|| regex::Regex::new(r"(?i)\b(?:https?://|www\.)\S+").expect("url regex"));
    let tag = TAG.get_or_init(|| regex::Regex::new(r"</?[A-Za-z][^>]*>").expect("tag regex"));
    let text = image.replace_all(text, "");
    let text = link.replace_all(&text, "$1");
    let text = url.replace_all(&text, "the link");
    let text = tag.replace_all(&text, "");
    let mut out = text.replace("**", "").replace("__", "").replace("~~", "").replace('`', "");
    // Single * or _ used for emphasis around a word.
    out = out
        .split(' ')
        .map(|w| w.trim_matches('*').trim_start_matches('_').trim_end_matches('_'))
        .collect::<Vec<_>>()
        .join(" ");
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The next piece to speak of a reply that is still streaming in: the whole sentences of
/// `speakable(full)` past the first `spoken` characters (all of it when `last`).
pub fn next_piece(full: &str, spoken: usize, last: bool) -> (String, usize) {
    let mut clean = speakable(&open_code_cut(full));
    if clean.chars().count() > MAX_SPOKEN_CHARS {
        clean = clean.chars().take(MAX_SPOKEN_CHARS).collect();
        if let Some(end) = clean.rfind(['.', '!', '?']) {
            clean.truncate(end + 1);
        }
    }
    let chars: Vec<char> = clean.chars().collect();
    if spoken >= chars.len() {
        return (String::new(), spoken);
    }
    let end = if last {
        chars.len()
    } else {
        // A sentence ends at . ! ? followed by a space (not "3.5" or "e.g." in the middle
        // of a word), or at the end of a line that was made to end like a sentence.
        let mut end = None;
        for i in spoken..chars.len().saturating_sub(1) {
            if matches!(chars[i], '.' | '!' | '?' | '…' | '。' | '！' | '？' | ';' | ':') && chars[i + 1] == ' ' {
                end = Some(i + 1);
            }
        }
        match end {
            Some(e) => e,
            None => return (String::new(), spoken),
        }
    };
    let piece: String = chars[spoken..end].iter().collect();
    (piece.trim().to_string(), end)
}

/// Everything after an unclosed code fence is code (still streaming, or never closed).
fn open_code_cut(full: &str) -> String {
    let fences = full.lines().filter(|l| l.trim_start().starts_with("```") || l.trim_start().starts_with("~~~")).count();
    let mut text = full.to_string();
    // A finished reply with an unclosed block: the block was the end of it.
    if fences % 2 == 1 {
        // Cut at the opening fence of the unclosed block.
        let mut seen = 0;
        let mut cut = text.len();
        let mut offset = 0;
        for line in full.split_inclusive('\n') {
            if line.trim_start().starts_with("```") || line.trim_start().starts_with("~~~") {
                seen += 1;
                if seen == fences {
                    cut = offset;
                    break;
                }
            }
            offset += line.len();
        }
        text.truncate(cut);
    }
    text
}

// =============================================================================================
// The speaker
// =============================================================================================

struct PlayQueue {
    samples: VecDeque<f32>,
    resampler: Option<(u32, Resampler)>,
    carry: Option<u8>,
    device_rate: u32,
}

/// The default speaker, fed 16-bit PCM at any rate. Clearing it stops the sound at once.
pub struct Player {
    queue: Arc<Mutex<PlayQueue>>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    rate: u32,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Player {
    pub fn open() -> Result<Player, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let queue = Arc::new(Mutex::new(PlayQueue { samples: VecDeque::new(), resampler: None, carry: None, device_rate: 48_000 }));
        let (ready_tx, ready_rx) = std_mpsc::channel::<Result<u32, String>>();
        let (thread_stop, thread_queue) = (stop.clone(), queue.clone());
        let thread = std::thread::Builder::new()
            .name("serika-speaker".into())
            .spawn(move || {
                use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
                let opened = (|| -> Result<(cpal::Stream, u32), String> {
                    let host = cpal::default_host();
                    let device = host.default_output_device().ok_or("No speaker or headphones were found.")?;
                    let supported = device.default_output_config().map_err(|e| format!("The speaker could not be opened: {e}"))?;
                    let rate = supported.sample_rate();
                    let channels = supported.channels().max(1) as usize;
                    let config = supported.config();
                    lock(&thread_queue).device_rate = rate;
                    let on_error = |err: cpal::Error| tracing::warn!("speaker: {err}");
                    macro_rules! build {
                        ($t:ty, $conv:expr) => {{
                            let q = thread_queue.clone();
                            device.build_output_stream::<$t, _, _>(
                                config.clone(),
                                move |data: &mut [$t], _| {
                                    let mut q = lock(&q);
                                    for frame in data.chunks_mut(channels) {
                                        let s = q.samples.pop_front().unwrap_or(0.0);
                                        for x in frame.iter_mut() {
                                            *x = $conv(s);
                                        }
                                    }
                                },
                                on_error,
                                Some(Duration::from_secs(3)),
                            )
                        }};
                    }
                    let stream = match supported.sample_format() {
                        cpal::SampleFormat::F32 => build!(f32, |s: f32| s),
                        cpal::SampleFormat::I16 => build!(i16, |s: f32| (s.clamp(-1.0, 1.0) * 32767.0) as i16),
                        cpal::SampleFormat::I32 => build!(i32, |s: f32| (s.clamp(-1.0, 1.0) as f64 * 2_147_483_647.0) as i32),
                        cpal::SampleFormat::U16 => build!(u16, |s: f32| ((s.clamp(-1.0, 1.0) * 32767.0) + 32768.0) as u16),
                        cpal::SampleFormat::F64 => build!(f64, |s: f32| s as f64),
                        other => return Err(format!("The speaker uses a sample format Serika cannot write ({other:?}).")),
                    }
                    .map_err(|e| format!("The speaker could not be opened: {e}"))?;
                    stream.play().map_err(|e| format!("The speaker could not be started: {e}"))?;
                    Ok((stream, rate))
                })();
                match opened {
                    Ok((stream, rate)) => {
                        let _ = ready_tx.send(Ok(rate));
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
            .map_err(|e| e.to_string())?;
        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(rate)) => Ok(Player { queue, stop, thread: Some(thread), rate }),
            Ok(Err(err)) => {
                let _ = thread.join();
                Err(err)
            }
            Err(_) => {
                stop.store(true, Ordering::SeqCst);
                Err("The speaker did not answer.".into())
            }
        }
    }

    /// Queue 16-bit little-endian mono PCM recorded at `rate`.
    pub fn push_pcm16(&self, bytes: &[u8], rate: u32) {
        let mut q = lock(&self.queue);
        let mut data: Vec<u8> = Vec::with_capacity(bytes.len() + 1);
        if let Some(b) = q.carry.take() {
            data.push(b);
        }
        data.extend_from_slice(bytes);
        if data.len() % 2 == 1 {
            q.carry = data.pop();
        }
        let samples: Vec<f32> = data.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0).collect();
        self.push_samples(&mut q, &samples, rate);
    }

    fn push_samples(&self, q: &mut PlayQueue, samples: &[f32], rate: u32) {
        let device = q.device_rate;
        if rate == device {
            q.samples.extend(samples.iter().copied());
            return;
        }
        if q.resampler.as_ref().map(|(r, _)| *r) != Some(rate) {
            q.resampler = Some((rate, Resampler::new(rate, device)));
        }
        let mut out = Vec::with_capacity(samples.len() * device as usize / rate.max(1) as usize + 8);
        if let Some((_, r)) = q.resampler.as_mut() {
            r.process(samples, &mut out);
        }
        q.samples.extend(out);
    }

    /// Push a little silence through so the resampler gives out the end of the speech.
    pub fn finish(&self, rate: u32) {
        let mut q = lock(&self.queue);
        let silence = vec![0.0f32; rate as usize / 10];
        self.push_samples(&mut q, &silence, rate);
    }

    /// Stop the sound now (barge-in, Stop).
    pub fn clear(&self) {
        let mut q = lock(&self.queue);
        q.samples.clear();
        q.carry = None;
        q.resampler = None;
    }

    /// Milliseconds of sound still queued.
    pub fn pending_ms(&self) -> u64 {
        lock(&self.queue).samples.len() as u64 * 1000 / self.rate.max(1) as u64
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

async fn open_player() -> Result<Arc<Player>, String> {
    tokio::task::spawn_blocking(Player::open).await.map_err(|e| e.to_string())?.map(Arc::new)
}

async fn drain(player: &Player, cancel: &CancellationToken) {
    while player.pending_ms() > 0 && !cancel.is_cancelled() {
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = tokio::time::sleep(Duration::from_millis(40)) => {}
        }
    }
}

// =============================================================================================
// Fish Audio sockets
// =============================================================================================

type Socket = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Open a Fish Audio WebSocket with the key in the Authorization header (marked sensitive, so
/// it never shows up in debug output).
async fn fish_socket(url: &str, key: &str, model: Option<&str>) -> Result<Socket, String> {
    open_socket(url, "Authorization", &format!("Bearer {key}"), model, false).await
}

/// The Duplex call through serika.dev (Serika+): the same frames, relayed.
async fn serika_socket(base: &str, token: &str) -> Result<Socket, String> {
    let ws = if let Some(rest) = base.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = base.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        base.to_string()
    };
    open_socket(&format!("{}/api/code/voice/call", ws.trim_end_matches('/')), "x-auth-token", token, None, true).await
}

async fn open_socket(url: &str, header: &'static str, secret: &str, model: Option<&str>, serika: bool) -> Result<Socket, String> {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::tungstenite::http::HeaderValue;
    let mut request = url.into_client_request().map_err(|e| e.to_string())?;
    let mut auth = HeaderValue::from_str(secret).map_err(|_| "The Fish Audio API key has characters a key cannot have.".to_string())?;
    auth.set_sensitive(true);
    request.headers_mut().insert(header, auth);
    if let Some(model) = model {
        if let Ok(value) = HeaderValue::from_str(model) {
            request.headers_mut().insert("model", value);
        }
    }
    let connect = tokio_tungstenite::connect_async(request);
    match tokio::time::timeout(Duration::from_secs(10), connect).await {
        Err(_) => Err("Fish Audio did not answer within 10 seconds.".into()),
        Ok(Ok((socket, _))) => Ok(socket),
        Ok(Err(err)) => Err(fish_connect_error(&err, serika)),
    }
}

/// Why serika.dev refused Serika+ voice, by HTTP status.
fn serika_refusal(status: u16) -> Option<String> {
    Some(match status {
        401 => "Sign in to Serika again to use the voice included with Serika+.".into(),
        402 | 403 => "Fish Audio voice is included with Serika+. Subscribe, or add your own Fish Audio key in Settings › Voice.".into(),
        429 => "Your Serika+ allowance is used up for now. It refills with your weekly reset.".into(),
        503 => "Serika+ voice is not available right now. Try again soon.".into(),
        _ => return None,
    })
}

fn fish_connect_error(err: &tokio_tungstenite::tungstenite::Error, serika: bool) -> String {
    use tokio_tungstenite::tungstenite::Error;
    match err {
        Error::Http(response) if serika => serika_refusal(response.status().as_u16())
            .unwrap_or_else(|| format!("serika.dev refused the call (HTTP {}).", response.status().as_u16())),
        Error::Http(response) => match response.status().as_u16() {
            401 => "Fish Audio did not accept the API key (Settings › Voice).".into(),
            402 => "The Fish Audio account is out of API credit, or the key's spend limit is reached.".into(),
            403 => "This Fish Audio key may not use real-time voice (it needs the realtime:write scope).".into(),
            429 => "Fish Audio is busy, or the account's concurrency limit is reached. Try again in a moment.".into(),
            code => format!("Fish Audio refused the connection (HTTP {code})."),
        },
        other => format!("Could not reach Fish Audio: {other}"),
    }
}

async fn send_mp(socket: &mut futures_util::stream::SplitSink<Socket, tokio_tungstenite::tungstenite::Message>, value: &Mp) -> Result<(), String> {
    socket
        .send(tokio_tungstenite::tungstenite::Message::binary(value.encode()))
        .await
        .map_err(|e| format!("Fish Audio connection: {e}"))
}

fn close_reason(code: u16) -> String {
    match code {
        1000 => "The call ended.".into(),
        4002 => "The Fish Audio key's spend limit was reached.".into(),
        4402 => "Your Serika+ allowance is used up for now, so the call ended.".into(),
        4408 => "Fish Audio ended the call: nothing was heard for too long.".into(),
        4413 => "Fish Audio ended the call at its 30-minute limit. Start a new one to keep talking.".into(),
        4429 | 1012 => "Fish Audio is busy. Try again in a moment.".into(),
        4400 | 1002 => "Fish Audio did not understand the call setup.".into(),
        other => format!("Fish Audio closed the connection (code {other})."),
    }
}

/// Speak text pieces with Fish Audio's streaming text-to-speech until the sender is dropped.
async fn speak_fish(
    key: &str,
    voice: &str,
    model: &str,
    mut pieces: mpsc::UnboundedReceiver<String>,
    player: Arc<Player>,
    cancel: CancellationToken,
) -> Result<(), String> {
    use tokio_tungstenite::tungstenite::Message;
    let socket = fish_socket(FISH_TTS_URL, key, Some(model)).await?;
    let (mut tx, mut rx) = socket.split();
    let mut request = vec![
        ("text", Mp::str("")),
        ("format", Mp::str("pcm")),
        ("sample_rate", Mp::Int(VOICE_RATE as i64)),
        ("latency", Mp::str("balanced")),
        ("normalize", Mp::Bool(true)),
    ];
    if !voice.is_empty() {
        request.push(("reference_id", Mp::str(voice)));
    }
    send_mp(&mut tx, &Mp::map(vec![("event", Mp::str("start")), ("request", Mp::map(request))])).await?;
    let mut text_done = false;
    loop {
        tokio::select! {
            _ = cancel.cancelled() => {
                let _ = send_mp(&mut tx, &Mp::map(vec![("event", Mp::str("stop"))])).await;
                return Ok(());
            }
            piece = pieces.recv(), if !text_done => match piece {
                Some(text) => {
                    send_mp(&mut tx, &Mp::map(vec![("event", Mp::str("text")), ("text", Mp::str(format!("{text} ")))])).await?;
                    send_mp(&mut tx, &Mp::map(vec![("event", Mp::str("flush"))])).await?;
                }
                None => {
                    text_done = true;
                    send_mp(&mut tx, &Mp::map(vec![("event", Mp::str("stop"))])).await?;
                }
            },
            msg = rx.next() => match msg {
                Some(Ok(Message::Binary(bytes))) => {
                    let event = Mp::decode(&bytes)?;
                    match event.get("event").and_then(Mp::as_str) {
                        Some("audio") => {
                            if let Some(Mp::Bin(pcm)) = event.get("audio") {
                                player.push_pcm16(pcm, VOICE_RATE);
                            }
                        }
                        Some("finish") => {
                            if event.text("reason") == "error" {
                                return Err("Fish Audio could not finish speaking.".into());
                            }
                            if text_done {
                                break;
                            }
                        }
                        Some("error") => return Err(format!("Fish Audio: {}", event.text("error"))),
                        _ => {}
                    }
                }
                Some(Ok(Message::Close(frame))) => {
                    if text_done {
                        break;
                    }
                    return Err(frame.map(|f| close_reason(f.code.into())).unwrap_or_else(|| "Fish Audio closed the connection.".into()));
                }
                Some(Ok(_)) => {}
                Some(Err(e)) => return Err(format!("Fish Audio connection: {e}")),
                None => {
                    if text_done {
                        break;
                    }
                    return Err("Fish Audio closed the connection.".into());
                }
            },
        }
    }
    player.finish(VOICE_RATE);
    drain(&player, &cancel).await;
    Ok(())
}

/// `POST /api/code/voice/tts`'s body; `character` only when the voice is that character's own.
fn serika_tts_body(text: &str, voice: &str, character: &str) -> Value {
    let mut body = json!({"text": text, "voice": voice, "format": "pcm", "sampleRate": VOICE_RATE});
    if !character.is_empty() && !voice.is_empty() {
        body["character"] = json!(character);
    }
    body
}

/// Speak text pieces through serika.dev (Serika+): one streamed request per sentence, played
/// as it arrives, while the next sentence is fetched.
async fn speak_serika(
    auth: SerikaAuth,
    voice: &str,
    character: &str,
    mut pieces: mpsc::UnboundedReceiver<String>,
    player: Arc<Player>,
    cancel: CancellationToken,
) -> Result<(), String> {
    let client = reqwest::Client::builder().connect_timeout(Duration::from_secs(10)).build().map_err(|e| e.to_string())?;
    loop {
        let text = tokio::select! {
            _ = cancel.cancelled() => return Ok(()),
            piece = pieces.recv() => match piece { Some(t) => t, None => break },
        };
        let mut refreshed = false;
        let response = loop {
            let (base, token) = auth(refreshed).await.ok_or("Sign in to Serika to use the voice included with Serika+.")?;
            let token = Zeroizing::new(token);
            let sent = client
                .post(format!("{}/api/code/voice/tts", base.trim_end_matches('/')))
                .header("x-auth-token", token.as_str())
                .json(&serika_tts_body(&text, voice, character))
                .send();
            let response = tokio::select! {
                _ = cancel.cancelled() => return Ok(()),
                r = sent => r.map_err(|e| format!("Could not reach serika.dev: {e}"))?,
            };
            if response.status().as_u16() == 401 && !refreshed {
                refreshed = true;
                continue;
            }
            break response;
        };
        let status = response.status().as_u16();
        if !response.status().is_success() {
            let body: Value = response.json().await.unwrap_or(Value::Null);
            return Err(body["error"].as_str().map(String::from).or_else(|| serika_refusal(status)).unwrap_or_else(|| format!("serika.dev voice failed (HTTP {status}).")));
        }
        let mut stream = response.bytes_stream();
        loop {
            tokio::select! {
                _ = cancel.cancelled() => return Ok(()),
                chunk = stream.next() => match chunk {
                    Some(Ok(bytes)) => player.push_pcm16(&bytes, VOICE_RATE),
                    Some(Err(e)) => return Err(format!("serika.dev voice: {e}")),
                    None => break,
                },
            }
        }
    }
    player.finish(VOICE_RATE);
    drain(&player, &cancel).await;
    Ok(())
}

// =============================================================================================
// The system voice
// =============================================================================================

#[cfg(windows)]
const NO_WINDOW: u32 = 0x0800_0000;

#[cfg(windows)]
const SAPI_SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
[Console]::InputEncoding = [Text.Encoding]::UTF8
Add-Type -AssemblyName System.Speech
$s = New-Object System.Speech.Synthesis.SpeechSynthesizer
if ($env:SERIKA_TTS_VOICE) { try { $s.SelectVoice($env:SERIKA_TTS_VOICE) } catch {} }
$s.Rate = [int]$env:SERIKA_TTS_RATE
while ($null -ne ($line = [Console]::In.ReadLine())) { if ($line.Trim()) { $s.Speak($line) } }
"#;

/// The system's own voices, by name.
pub async fn local_voices() -> Vec<String> {
    #[cfg(windows)]
    {
        let mut cmd = tokio::process::Command::new("powershell");
        cmd.args(["-NoProfile", "-NonInteractive", "-Command",
            "Add-Type -AssemblyName System.Speech; (New-Object System.Speech.Synthesis.SpeechSynthesizer).GetInstalledVoices() | Where-Object { $_.Enabled } | ForEach-Object { $_.VoiceInfo.Name }"])
            .stdin(std::process::Stdio::null())
            .creation_flags(NO_WINDOW)
            .kill_on_drop(true);
        return match tokio::time::timeout(Duration::from_secs(10), cmd.output()).await {
            Ok(Ok(out)) => String::from_utf8_lossy(&out.stdout).lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect(),
            _ => Vec::new(),
        };
    }
    #[cfg(target_os = "macos")]
    {
        let mut cmd = tokio::process::Command::new("say");
        cmd.args(["-v", "?"]).stdin(std::process::Stdio::null()).kill_on_drop(true);
        return match tokio::time::timeout(Duration::from_secs(10), cmd.output()).await {
            // "Samantha            en_US    # Hello, my name is Samantha."
            Ok(Ok(out)) => String::from_utf8_lossy(&out.stdout)
                .lines()
                .filter_map(|l| l.split("  ").next().map(str::trim))
                .filter(|l| !l.is_empty())
                .map(String::from)
                .collect(),
            _ => Vec::new(),
        };
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        Vec::new()
    }
}

/// Whether this system has a voice Serika can use without Fish Audio.
pub fn local_supported() -> bool {
    if cfg!(any(windows, target_os = "macos")) {
        return true;
    }
    ["spd-say", "espeak-ng", "espeak"].iter().any(|b| which(b))
}

fn which(binary: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(binary).is_file()))
}

/// Speak text pieces with the system voice until the sender is dropped.
async fn speak_local(voice: &str, rate: i32, mut pieces: mpsc::UnboundedReceiver<String>, cancel: CancellationToken) -> Result<(), String> {
    use tokio::io::AsyncWriteExt;
    #[cfg(windows)]
    {
        // One PowerShell for the whole reply: it speaks each line as it arrives.
        let mut cmd = tokio::process::Command::new("powershell");
        cmd.args(["-NoProfile", "-NonInteractive", "-Command", SAPI_SCRIPT])
            .env("SERIKA_TTS_VOICE", voice)
            .env("SERIKA_TTS_RATE", rate.clamp(-10, 10).to_string())
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(NO_WINDOW)
            .kill_on_drop(true);
        let mut child = cmd.spawn().map_err(|e| format!("The Windows voice could not start: {e}"))?;
        let mut stdin = child.stdin.take();
        loop {
            tokio::select! {
                _ = cancel.cancelled() => {
                    let _ = child.kill().await;
                    return Ok(());
                }
                piece = pieces.recv() => match piece {
                    Some(text) => {
                        if let Some(input) = stdin.as_mut() {
                            let line = text.replace(['\r', '\n'], " ") + "\n";
                            let _ = input.write_all(line.as_bytes()).await;
                            let _ = input.flush().await;
                        }
                    }
                    None => break,
                },
            }
        }
        drop(stdin);
        tokio::select! {
            _ = cancel.cancelled() => { let _ = child.kill().await; }
            _ = child.wait() => {}
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        // One process per sentence (macOS `say`, Linux speech-dispatcher or eSpeak).
        while let Some(text) = tokio::select! {
            _ = cancel.cancelled() => None,
            piece = pieces.recv() => piece,
        } {
            let mut cmd = if cfg!(target_os = "macos") {
                let mut c = tokio::process::Command::new("say");
                if !voice.is_empty() {
                    c.args(["-v", voice]);
                }
                c.args(["-r", &(175 + rate.clamp(-10, 10) * 15).to_string(), "-f", "-"]);
                c
            } else if which("spd-say") {
                let mut c = tokio::process::Command::new("spd-say");
                c.args(["-w", "-e", "-r", &(rate.clamp(-10, 10) * 10).to_string()]);
                c
            } else {
                let mut c = tokio::process::Command::new(if which("espeak-ng") { "espeak-ng" } else { "espeak" });
                c.arg("--stdin");
                c
            };
            cmd.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).kill_on_drop(true);
            let mut child = cmd.spawn().map_err(|e| format!("The system voice could not start: {e}"))?;
            if let Some(mut input) = child.stdin.take() {
                let _ = input.write_all(text.as_bytes()).await;
            }
            tokio::select! {
                _ = cancel.cancelled() => { let _ = child.kill().await; return Ok(()); }
                _ = child.wait() => {}
            }
        }
        Ok(())
    }
}

// =============================================================================================
// The phone call: Fish Audio Duplex (live-3)
// =============================================================================================

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CallOptions {
    /// Microphone name; empty is the system default.
    pub device: String,
    /// Fish Voice Library reference ID; empty: Fish's default voice.
    pub voice: String,
    /// Language Serika speaks (en, zh, ja, es, pt, fr, de, ko).
    pub language: String,
    /// "serika": through serika.dev (Serika+); otherwise the user's own key.
    pub via: String,
}

enum CallMsg {
    Reply { id: String, text: String, last: bool },
    Cancel,
}

struct Call {
    serial: u64,
    cancel: CancellationToken,
    tx: mpsc::UnboundedSender<CallMsg>,
    player: Arc<Player>,
}

/// One phone call: the microphone in, Serika's voice out, Fish detecting turns between them.
async fn run_call(
    route: Route,
    options: CallOptions,
    player: Arc<Player>,
    mut msgs: mpsc::UnboundedReceiver<CallMsg>,
    cancel: CancellationToken,
    listener: Listener,
    ready: tokio::sync::oneshot::Sender<Result<Value, String>>,
) {
    use tokio_tungstenite::tungstenite::Message;
    let emit = |v: Value| listener(v);
    let setup = async {
        let socket = match &route {
            Route::Key(key) => fish_socket(FISH_DUPLEX_URL, key, None).await?,
            Route::Serika { base, token } => serika_socket(base, token).await?,
        };
        let (mut tx, mut rx) = socket.split();
        let mut start = vec![
            ("type", Mp::str("session.start")),
            (
                "audio",
                Mp::map(vec![
                    ("encoding", Mp::str("pcm_s16le")),
                    ("sample_rate", Mp::Int(voice::SAMPLE_RATE as i64)),
                    ("output_sample_rate", Mp::Int(VOICE_RATE as i64)),
                    ("noise_cancellation", Mp::Bool(true)),
                ]),
            ),
            ("turns", Mp::map(vec![("interim", Mp::Bool(true)), ("speech_started", Mp::Bool(true))])),
            ("keyterms", Mp::Arr(vec![Mp::str("Serika"), Mp::str("Serika Pilot"), Mp::str("Serika Code")])),
            ("playback", Mp::map(vec![("delay_ms", Mp::Int(120))])),
            ("session_ending", Mp::Bool(true)),
        ];
        if !options.voice.trim().is_empty() {
            start.push(("voice", Mp::map(vec![("reference_id", Mp::str(options.voice.trim()))])));
        }
        if CALL_LANGUAGES.contains(&options.language.as_str()) {
            start.push(("language", Mp::str(options.language.clone())));
        }
        send_mp(&mut tx, &Mp::map(start)).await?;
        // session.started, within a few seconds
        let started = tokio::time::timeout(Duration::from_secs(8), async {
            while let Some(msg) = rx.next().await {
                match msg {
                    Ok(Message::Binary(bytes)) => {
                        let event = Mp::decode(&bytes)?;
                        match event.get("type").and_then(Mp::as_str) {
                            Some("session.started") => return Ok(event),
                            Some("error") => return Err(format!("Fish Audio: {}", event.text("message"))),
                            _ => {}
                        }
                    }
                    Ok(Message::Close(frame)) => return Err(frame.map(|f| close_reason(f.code.into())).unwrap_or_else(|| "Fish Audio closed the connection.".into())),
                    Ok(_) => {}
                    Err(e) => return Err(format!("Fish Audio connection: {e}")),
                }
            }
            Err("Fish Audio closed the connection.".to_string())
        })
        .await
        .map_err(|_| "Fish Audio did not start the call within 8 seconds.".to_string())??;
        let out_rate = started.get("audio").and_then(|a| a.get("output_sample_rate")).and_then(Mp::as_i64).unwrap_or(VOICE_RATE as i64) as u32;
        Ok::<_, String>((tx, rx, out_rate))
    };
    let (mut tx, mut rx, out_rate) = match setup.await {
        Ok(parts) => parts,
        Err(err) => {
            let _ = ready.send(Err(err));
            return;
        }
    };

    // The microphone on its own thread: 40 ms frames of 16-bit PCM, and the level meter.
    let clock = Instant::now();
    let (chunk_tx, chunk_rx) = std_mpsc::sync_channel::<voice::Chunk>(1024);
    let mic = match tokio::task::spawn_blocking({
        let device = options.device.clone();
        move || voice::open_mic(&device, clock, chunk_tx)
    })
    .await
    {
        Ok(Ok(mic)) => mic,
        Ok(Err(err)) => {
            let _ = ready.send(Err(err));
            return;
        }
        Err(err) => {
            let _ = ready.send(Err(err.to_string()));
            return;
        }
    };
    let _ = ready.send(Ok(json!({"device": mic.device, "rate": mic.rate, "channels": mic.channels, "engine": "fish"})));
    let (frame_tx, mut frame_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let speaking = Arc::new(AtomicBool::new(false));
    let mic_stop = Arc::new(AtomicBool::new(false));
    let pump = {
        let (speaking, mic_stop, listener) = (speaking.clone(), mic_stop.clone(), listener.clone());
        std::thread::Builder::new().name("serika-call-mic".into()).spawn(move || {
            const FRAME: usize = 640; // 40 ms at 16 kHz
            let mut pending: Vec<f32> = Vec::with_capacity(FRAME * 2);
            let mut smoothed = 0.0f32;
            let mut tick = 0u32;
            while !mic_stop.load(Ordering::SeqCst) {
                let Ok(chunk) = chunk_rx.recv_timeout(Duration::from_millis(100)) else { continue };
                pending.extend_from_slice(&chunk.samples);
                while pending.len() >= FRAME {
                    let frame: Vec<f32> = pending.drain(..FRAME).collect();
                    let m = voice::meter(voice::frame_db(&frame));
                    smoothed = if m > smoothed { m } else { smoothed * 0.8 + m * 0.2 };
                    tick += 1;
                    if tick % 2 == 0 {
                        listener(json!({"kind": "level", "level": (smoothed * 100.0).round() / 100.0, "speaking": speaking.load(Ordering::SeqCst)}));
                    }
                    let bytes: Vec<u8> = frame.iter().flat_map(|s| ((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes()).collect();
                    if frame_tx.send(bytes).is_err() {
                        return;
                    }
                }
            }
        })
    };

    emit(json!({"kind": "state", "listening": true, "loading": false, "model": "fish", "engine": "fish"}));
    let mut utterance = 0u64;
    let mut reply: Option<String> = None;
    let mut last_turn = Instant::now();
    let mut ended: Option<String> = None;
    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = tokio::time::sleep_until(tokio::time::Instant::from_std(last_turn + CALL_IDLE)) => {
                ended = Some("The call hung up after five quiet minutes.".into());
                break;
            }
            frame = frame_rx.recv() => match frame {
                Some(bytes) => {
                    if let Err(err) = send_mp(&mut tx, &Mp::map(vec![("type", Mp::str("audio")), ("data", Mp::Bin(bytes))])).await {
                        ended = Some(err);
                        break;
                    }
                }
                None => {
                    ended = Some("The microphone stopped.".into());
                    break;
                }
            },
            msg = msgs.recv() => match msg {
                Some(CallMsg::Reply { id, text, last }) => {
                    if reply.as_deref() != Some(id.as_str()) {
                        if let Some(old) = reply.take() {
                            let _ = send_mp(&mut tx, &Mp::map(vec![("type", Mp::str("reply.cancel")), ("reply_id", Mp::str(old))])).await;
                        }
                        reply = Some(id.clone());
                    }
                    let frame = Mp::map(vec![
                        ("type", Mp::str("reply.text")),
                        ("reply_id", Mp::str(id.chars().take(64).collect::<String>())),
                        ("text", Mp::str(text)),
                        ("last", Mp::Bool(last)),
                    ]);
                    if let Err(err) = send_mp(&mut tx, &frame).await {
                        ended = Some(err);
                        break;
                    }
                }
                Some(CallMsg::Cancel) => {
                    player.clear();
                    if let Some(old) = reply.take() {
                        let _ = send_mp(&mut tx, &Mp::map(vec![("type", Mp::str("reply.cancel")), ("reply_id", Mp::str(old))])).await;
                    }
                    emit(json!({"kind": "speak", "on": false}));
                }
                None => break,
            },
            msg = rx.next() => match msg {
                Some(Ok(Message::Binary(bytes))) => {
                    let Ok(event) = Mp::decode(&bytes) else { continue };
                    match event.get("type").and_then(Mp::as_str).unwrap_or_default() {
                        "audio" => {
                            if let Some(Mp::Bin(pcm)) = event.get("data") {
                                player.push_pcm16(pcm, out_rate);
                            }
                        }
                        "turn.speech_started" => {
                            speaking.store(true, Ordering::SeqCst);
                            utterance += 1;
                            emit(json!({"kind": "speech", "on": true, "utterance": utterance}));
                        }
                        "turn.speech_ended" => speaking.store(false, Ordering::SeqCst),
                        "turn.interim" => {
                            emit(json!({"kind": "partial", "utterance": utterance, "text": event.text("text"), "atMs": clock.elapsed().as_millis() as u64}));
                        }
                        "turn.committed" => {
                            last_turn = Instant::now();
                            speaking.store(false, Ordering::SeqCst);
                            let text = event.text("text").trim().to_string();
                            // An "aside" (talking to someone else in the room) is not for Serika.
                            if event.text("kind") == "turn" && !text.is_empty() {
                                emit(json!({
                                    "kind": "final",
                                    "utterance": utterance,
                                    "text": text,
                                    "rest": text,
                                    "command": voice::classify_utterance(&text),
                                    "game": false,
                                    "duplex": true,
                                    "turnId": event.text("turn_id"),
                                    "atMs": clock.elapsed().as_millis() as u64,
                                }));
                            }
                        }
                        "reply.started" => emit(json!({"kind": "speak", "on": true, "engine": "fish"})),
                        "reply.interrupted" => {
                            player.clear();
                            emit(json!({"kind": "barge", "heard": event.text("heard_text")}));
                        }
                        "reply.done" => {
                            if reply.as_deref() == Some(event.text("reply_id").as_str()) {
                                reply = None;
                            }
                            emit(json!({"kind": "speak", "on": false, "status": event.text("status")}));
                        }
                        "session.ending" => emit(json!({"kind": "warning", "code": "callEnding", "message": "The Fish Audio call ends soon (30-minute limit)."})),
                        "error" => {
                            let message = format!("Fish Audio: {}", event.text("message"));
                            if event.get("recoverable").and_then(Mp::as_bool) == Some(false) {
                                ended = Some(message);
                                break;
                            }
                            tracing::warn!("voice call: {message}");
                        }
                        _ => {}
                    }
                }
                Some(Ok(Message::Close(frame))) => {
                    let reason = frame.map(|f| close_reason(f.code.into())).unwrap_or_else(|| "Fish Audio closed the connection.".into());
                    if reason != "The call ended." {
                        ended = Some(reason);
                    }
                    break;
                }
                Some(Ok(_)) => {}
                Some(Err(e)) => {
                    ended = Some(format!("Fish Audio connection: {e}"));
                    break;
                }
                None => break,
            },
        }
    }
    mic_stop.store(true, Ordering::SeqCst);
    let _ = tokio::task::spawn_blocking(move || mic.stop()).await;
    if let Ok(pump) = pump {
        let _ = tokio::task::spawn_blocking(move || pump.join()).await;
    }
    let _ = tx.send(Message::Close(None)).await;
    player.clear();
    if let Some(message) = ended {
        emit(json!({"kind": "warning", "code": "call", "message": message}));
    }
    emit(json!({"kind": "speak", "on": false}));
    emit(json!({"kind": "state", "listening": false, "loading": false, "engine": "fish"}));
}

// =============================================================================================
// SpeechHost: what the app uses
// =============================================================================================

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SayRequest {
    /// One reply: pieces with the same id continue it; a new id stops the old one.
    pub id: String,
    /// The reply so far (Markdown); only what is new and complete is spoken.
    pub text: String,
    /// The reply is complete.
    pub last: bool,
    /// "fish" (own key), "serika" (Serika+, through serika.dev) or "local".
    pub engine: String,
    /// A Fish voice reference ID, or a system voice name.
    pub voice: String,
    /// Fish text-to-speech model.
    pub model: String,
    /// System voice speed, -10..10.
    pub rate: i32,
    /// The serika.dev character the agent plays, when `voice` is that character's own voice:
    /// serika.dev lets a character's voice speak for everyone who chats with it.
    pub character: String,
}

struct Job {
    id: String,
    tx: Option<mpsc::UnboundedSender<String>>,
    cancel: CancellationToken,
    spoken: usize,
    said: String,
    serial: u64,
}

struct Inner {
    listener: Mutex<Option<Listener>>,
    voice: Mutex<Option<VoiceHost>>,
    job: Mutex<Option<Job>>,
    call: Mutex<Option<Call>>,
    call_spoken: Mutex<(String, usize)>,
    key: Mutex<Option<Zeroizing<String>>>,
    serika: Mutex<Option<SerikaAuth>>,
    serial: AtomicU64,
}

#[derive(Clone)]
pub struct SpeechHost {
    inner: Arc<Inner>,
}

impl Default for SpeechHost {
    fn default() -> Self {
        Self::new()
    }
}

impl SpeechHost {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Inner {
                listener: Mutex::new(None),
                voice: Mutex::new(None),
                job: Mutex::new(None),
                call: Mutex::new(None),
                call_spoken: Mutex::new((String::new(), 0)),
                key: Mutex::new(None),
                serika: Mutex::new(None),
                serial: AtomicU64::new(0),
            }),
        }
    }

    /// Events go out as `voice` events: `speak` {on}, `barge`, and during a call the same
    /// `state` / `level` / `partial` / `final` events the local engine sends.
    pub fn set_listener(&self, listener: Listener) {
        *lock(&self.inner.listener) = Some(listener);
    }

    /// The listening session, told what Serika is saying (echo and barge-in).
    pub fn set_voice(&self, voice: VoiceHost) {
        *lock(&self.inner.voice) = Some(voice);
    }

    /// How to reach serika.dev for Serika+ voice (the app's signed-in session).
    pub fn set_serika(&self, auth: SerikaAuth) {
        *lock(&self.inner.serika) = Some(auth);
    }

    fn listener(&self) -> Listener {
        lock(&self.inner.listener).clone().unwrap_or_else(|| Arc::new(|_| {}))
    }

    fn voice(&self) -> Option<VoiceHost> {
        lock(&self.inner.voice).clone()
    }

    /// The Fish Audio key from the credential store (cached in memory, zeroed on drop).
    fn key(&self) -> Option<Zeroizing<String>> {
        if let Some(key) = lock(&self.inner.key).as_ref() {
            return Some(key.clone());
        }
        let loaded = crate::credentials::load_secret(FISH_KEY).ok().flatten().map(Zeroizing::new);
        if let Some(key) = &loaded {
            *lock(&self.inner.key) = Some(key.clone());
        }
        loaded
    }

    pub fn has_key(&self) -> bool {
        self.key().is_some()
    }

    /// Save (or with an empty value, remove) the Fish Audio key.
    pub fn set_key(&self, key: &str) -> Result<(), String> {
        let key = Zeroizing::new(key.trim().to_string());
        if !key.is_empty() && (key.len() < 16 || key.len() > 512 || key.chars().any(char::is_whitespace)) {
            return Err("That does not look like a Fish Audio API key.".into());
        }
        crate::credentials::save_secret(FISH_KEY, &key).map_err(|e| e.to_string())?;
        *lock(&self.inner.key) = (!key.is_empty()).then(|| key.clone());
        Ok(())
    }

    pub fn calling(&self) -> bool {
        lock(&self.inner.call).is_some()
    }

    pub fn speaking(&self) -> bool {
        lock(&self.inner.job).is_some()
    }

    pub fn status(&self) -> Value {
        json!({
            "keySet": self.has_key(),
            "localSupported": local_supported(),
            "speaking": self.speaking(),
            "calling": self.calling(),
            "fishVoices": FISH_VOICES.iter().map(|(name, id)| json!({"name": name, "id": id})).collect::<Vec<_>>(),
            "fishModels": FISH_MODELS.iter().map(|(id, label)| json!({"id": id, "label": label})).collect::<Vec<_>>(),
            "callLanguages": CALL_LANGUAGES,
            "signupUrl": FISH_SIGNUP_URL,
        })
    }

    /// Speak a reply (or the next part of it). During a call the text goes to the call.
    pub fn say(&self, request: SayRequest) -> Result<(), String> {
        if request.id.is_empty() {
            return Err("speech.say needs an id".into());
        }
        if self.calling() {
            return self.say_on_call(request);
        }
        let mut guard = lock(&self.inner.job);
        if guard.as_ref().is_some_and(|j| j.id != request.id) {
            if let Some(old) = guard.take() {
                old.cancel.cancel();
            }
        }
        if guard.is_none() {
            let (piece, _) = next_piece(&request.text, 0, request.last);
            if piece.is_empty() && request.last {
                return Ok(());
            }
            let fish = request.engine == "fish";
            let serika = request.engine == "serika";
            if fish && self.key().is_none() {
                return Err("Add a Fish Audio API key in Settings › Voice, or pick the system voice.".into());
            }
            let serika_auth = if serika {
                Some(lock(&self.inner.serika).clone().ok_or("Sign in to Serika to use the voice included with Serika+.")?)
            } else {
                None
            };
            let (tx, rx) = mpsc::unbounded_channel();
            let cancel = CancellationToken::new();
            let serial = self.inner.serial.fetch_add(1, Ordering::SeqCst) + 1;
            *guard = Some(Job { id: request.id.clone(), tx: Some(tx), cancel: cancel.clone(), spoken: 0, said: String::new(), serial });
            let host = self.clone();
            let request2 = request.clone();
            let key = if fish { self.key() } else { None };
            tokio::spawn(async move {
                host.listener()(json!({"kind": "speak", "on": true, "engine": request2.engine}));
                let result = match (key, serika_auth) {
                    (Some(key), _) => match open_player().await {
                        Ok(player) => speak_fish(&key, &request2.voice, if request2.model.is_empty() { "s3-pro" } else { request2.model.as_str() }, rx, player, cancel.clone()).await,
                        Err(err) => Err(err),
                    },
                    (None, Some(auth)) => match open_player().await {
                        Ok(player) => speak_serika(auth, &request2.voice, &request2.character, rx, player, cancel.clone()).await,
                        Err(err) => Err(err),
                    },
                    (None, None) => speak_local(&request2.voice, request2.rate, rx, cancel.clone()).await,
                };
                host.finished(serial, result);
            });
        }
        let job = guard.as_mut().expect("job just set");
        let (piece, spoken) = next_piece(&request.text, job.spoken, request.last);
        job.spoken = spoken;
        if !piece.is_empty() {
            if !job.said.is_empty() {
                job.said.push(' ');
            }
            job.said.push_str(&piece);
            if let Some(tx) = job.tx.as_ref() {
                let _ = tx.send(piece);
            }
            if let Some(voice) = self.voice() {
                voice.set_speaking(Some(job.said.clone()));
            }
        }
        if request.last {
            job.tx = None; // the speaker finishes what it has, then stops
        }
        Ok(())
    }

    fn say_on_call(&self, request: SayRequest) -> Result<(), String> {
        let (piece, last) = {
            let mut spoken = lock(&self.inner.call_spoken);
            if spoken.0 != request.id {
                *spoken = (request.id.clone(), 0);
            }
            let (piece, upto) = next_piece(&request.text, spoken.1, request.last);
            spoken.1 = upto;
            (piece, request.last)
        };
        if piece.is_empty() && !last {
            return Ok(());
        }
        if let Some(call) = lock(&self.inner.call).as_ref() {
            let _ = call.tx.send(CallMsg::Reply { id: request.id, text: piece, last });
        }
        Ok(())
    }

    fn finished(&self, serial: u64, result: Result<(), String>) {
        let mine = {
            let mut guard = lock(&self.inner.job);
            if guard.as_ref().is_some_and(|j| j.serial == serial) {
                guard.take();
                true
            } else {
                false
            }
        };
        if let Err(err) = result {
            tracing::warn!("speech: {err}");
            self.listener()(json!({"kind": "warning", "code": "speak", "message": err}));
        }
        if mine {
            if let Some(voice) = self.voice() {
                voice.set_speaking(None);
                // Wake-word mode: a follow-up needs no "hey Serika" for a few seconds.
                voice.awake(8000);
            }
            self.listener()(json!({"kind": "speak", "on": false}));
        }
    }

    /// Stop speaking now (Stop, or someone talked over her).
    pub fn stop(&self) {
        if let Some(job) = lock(&self.inner.job).take() {
            job.cancel.cancel();
            if let Some(voice) = self.voice() {
                voice.set_speaking(None);
            }
            self.listener()(json!({"kind": "speak", "on": false}));
        }
        if let Some(call) = lock(&self.inner.call).as_ref() {
            call.player.clear();
            let _ = call.tx.send(CallMsg::Cancel);
        }
    }

    /// Start a Fish Audio Duplex call. Opt-in cloud audio: the microphone streams to Fish
    /// Audio until the call ends.
    pub async fn call_start(&self, options: CallOptions) -> Result<Value, String> {
        self.call_stop();
        self.stop();
        let route = if options.via == "serika" {
            let auth = lock(&self.inner.serika).clone().ok_or("Sign in to Serika to use calls included with Serika+.")?;
            let (base, token) = auth(false).await.ok_or("Sign in to Serika to use calls included with Serika+.")?;
            Route::Serika { base, token: Zeroizing::new(token) }
        } else {
            Route::Key(self.key().ok_or("Add a Fish Audio API key in Settings › Voice to talk over Fish Audio.")?)
        };
        let listener = self.listener();
        listener(json!({"kind": "state", "listening": true, "loading": true, "model": "fish", "engine": "fish"}));
        let player = match open_player().await {
            Ok(p) => p,
            Err(err) => {
                listener(json!({"kind": "state", "listening": false, "loading": false, "engine": "fish"}));
                return Err(err);
            }
        };
        let (tx, rx) = mpsc::unbounded_channel();
        let cancel = CancellationToken::new();
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let serial = self.inner.serial.fetch_add(1, Ordering::SeqCst) + 1;
        *lock(&self.inner.call) = Some(Call { serial, cancel: cancel.clone(), tx, player: player.clone() });
        let host = self.clone();
        let task_cancel = cancel.clone();
        tokio::spawn(async move {
            run_call(route, options, player, rx, task_cancel, host.listener(), ready_tx).await;
            // Only clear the call this task ran (a new one may have started).
            let mut call = lock(&host.inner.call);
            if call.as_ref().is_some_and(|c| c.serial == serial) {
                call.take();
            }
        });
        match ready_rx.await {
            Ok(Ok(reply)) => Ok(reply),
            Ok(Err(err)) => {
                lock(&self.inner.call).take();
                cancel.cancel();
                listener(json!({"kind": "state", "listening": false, "loading": false, "engine": "fish"}));
                Err(err)
            }
            Err(_) => {
                lock(&self.inner.call).take();
                Err("The call stopped while starting.".into())
            }
        }
    }

    /// The signed-in user's serika.dev voices and the public ones (`GET /api/voices/available-voices`):
    /// `{voices: [{id (Fish voice ID), name, own, public, character}], selected}`. Their Fish IDs
    /// work as `voice` for Serika+ speech and calls.
    pub async fn serika_voices(&self) -> Result<Value, String> {
        let auth = lock(&self.inner.serika).clone().ok_or("Sign in to Serika to use your serika.dev voices.")?;
        let client = reqwest::Client::builder().timeout(Duration::from_secs(15)).build().map_err(|e| e.to_string())?;
        let mut refreshed = false;
        let body: Value = loop {
            let (base, token) = auth(refreshed).await.ok_or("Sign in to Serika to use your serika.dev voices.")?;
            let token = Zeroizing::new(token);
            let response = client
                .get(format!("{}/api/voices/available-voices", base.trim_end_matches('/')))
                .header("x-auth-token", token.as_str())
                .send()
                .await
                .map_err(|e| format!("Could not reach serika.dev: {e}"))?;
            if response.status().as_u16() == 401 && !refreshed {
                refreshed = true;
                continue;
            }
            if !response.status().is_success() {
                return Err(format!("serika.dev voices: HTTP {}", response.status().as_u16()));
            }
            break response.json().await.map_err(|e| e.to_string())?;
        };
        Ok(serika_voice_list(&body))
    }

    /// Hang up.
    pub fn call_stop(&self) {
        if let Some(call) = lock(&self.inner.call).take() {
            call.cancel.cancel();
            call.player.clear();
        }
    }
}

/// The app's view of serika.dev's voice list: usable voices only (trained or created, with a
/// Fish model), yours first, then public ones by name.
pub fn serika_voice_list(body: &Value) -> Value {
    let mut voices: Vec<Value> = body["voices"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|v| v["fishAudioId"].as_str().is_some_and(|id| !id.is_empty()))
        .filter(|v| !matches!(v["status"].as_str(), Some("training" | "failed")))
        .map(|v| {
            json!({
                "id": v["fishAudioId"],
                "name": v["name"].as_str().unwrap_or("Voice"),
                "own": v["isOwner"].as_bool().unwrap_or(false),
                "public": v["isPublic"].as_bool().unwrap_or(false),
                "character": v["character"]["name"].as_str().unwrap_or(""),
            })
        })
        .collect();
    voices.sort_by(|a, b| {
        b["own"].as_bool().cmp(&a["own"].as_bool()).then_with(|| a["name"].as_str().unwrap_or("").to_lowercase().cmp(&b["name"].as_str().unwrap_or("").to_lowercase()))
    });
    json!({"voices": voices, "selected": body["selectedVoice"]["fishAudioId"]})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_persona_voice_names_its_character_to_serika_dev() {
        let body = serika_tts_body("Hi.", "f2", "c1");
        assert_eq!(body["voice"], "f2");
        assert_eq!(body["character"], "c1");
        assert!(serika_tts_body("Hi.", "f2", "").get("character").is_none());
        let say: SayRequest = serde_json::from_value(json!({"id": "r", "text": "x", "voice": "f2", "character": "c1"})).unwrap();
        assert_eq!(say.character, "c1");
    }

    #[test]
    fn serika_voices_are_listed_yours_first_and_only_when_ready() {
        let body = json!({
            "voices": [
                {"id": "1", "name": "zed", "fishAudioId": "aaa", "isPublic": true, "status": "trained", "isOwner": false},
                {"id": "2", "name": "Mine", "fishAudioId": "bbb", "isPublic": false, "status": "created", "isOwner": true, "character": {"name": "Rin"}},
                {"id": "3", "name": "Busy", "fishAudioId": "ccc", "isPublic": true, "status": "training", "isOwner": false},
                {"id": "4", "name": "Alpha", "fishAudioId": "", "isPublic": true, "status": "trained", "isOwner": false},
                {"id": "5", "name": "Amy", "fishAudioId": "ddd", "isPublic": true, "status": "trained", "isOwner": false}
            ],
            "selectedVoice": {"voiceId": "2", "fishAudioId": "bbb"}
        });
        let list = serika_voice_list(&body);
        let names: Vec<&str> = list["voices"].as_array().unwrap().iter().map(|v| v["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["Mine", "Amy", "zed"]);
        assert_eq!(list["voices"][0]["character"], "Rin");
        assert_eq!(list["selected"], "bbb");
    }

    #[test]
    fn messagepack_round_trips_what_fish_sends() {
        let value = Mp::map(vec![
            ("type", Mp::str("reply.done")),
            ("seq", Mp::Int(70_000)),
            ("neg", Mp::Int(-200)),
            ("tiny", Mp::Int(-3)),
            ("big", Mp::Int(5_000_000_000)),
            ("ok", Mp::Bool(true)),
            ("nothing", Mp::Nil),
            ("ratio", Mp::Float(0.25)),
            ("data", Mp::Bin(vec![1, 2, 3, 255])),
            ("long", Mp::str("x".repeat(300))),
            ("list", Mp::Arr((0..20).map(Mp::Int).collect())),
        ]);
        let bytes = value.encode();
        assert_eq!(Mp::decode(&bytes).unwrap(), value);
        assert_eq!(Mp::decode(&bytes).unwrap().get("type").and_then(Mp::as_str), Some("reply.done"));
        // fixmap {"a": 1} as another encoder writes it
        assert_eq!(Mp::decode(&[0x81, 0xa1, b'a', 0x01]).unwrap(), Mp::map(vec![("a", Mp::Int(1))]));
        // float32 and a cut-short frame
        assert_eq!(Mp::decode(&[0xca, 0x3f, 0x80, 0x00, 0x00]).unwrap(), Mp::Float(1.0));
        assert!(Mp::decode(&[0xda, 0x00]).is_err());
        assert_eq!(Mp::from_json(&json!({"n": 3, "s": "x"})).get("n").and_then(Mp::as_i64), Some(3));
    }

    #[test]
    fn replies_are_read_without_markdown() {
        let md = "## Done\n\nI **opened** [Chrome](https://google.com) and ran `ls`:\n\n```sh\nls -la\n```\n\n- first item\n- second item\n\nSee https://example.com/x for more.";
        assert_eq!(speakable(md), "Done. I opened Chrome and ran ls: first item. second item. See the link for more.");
        assert_eq!(speakable("| a | b |\n|---|---|\n| 1 | 2 |"), "a, b. 1, 2.");
        assert_eq!(speakable("1. Open it\n2) Close it"), "Open it. Close it.");
    }

    #[test]
    fn a_streaming_reply_is_spoken_a_sentence_at_a_time() {
        let (piece, at) = next_piece("Sure. I will open the", 0, false);
        assert_eq!(piece, "Sure.");
        let (piece, at) = next_piece("Sure. I will open the folder now. Then", at, false);
        assert_eq!(piece, "I will open the folder now.");
        let (piece, at2) = next_piece("Sure. I will open the folder now. Then", at, false);
        assert_eq!((piece.as_str(), at2), ("", at));
        let (piece, _) = next_piece("Sure. I will open the folder now. Then done", at, true);
        assert_eq!(piece, "Then done.");
        // An open code block is not read while it streams.
        let (piece, _) = next_piece("Here it is:\n```rust\nfn main() {", 0, false);
        assert_eq!(piece, "");
        let (piece, _) = next_piece("Here it is:\n```rust\nfn main() {}\n```\nThat is all.", 0, true);
        assert_eq!(piece, "Here it is: That is all.");
    }
}
