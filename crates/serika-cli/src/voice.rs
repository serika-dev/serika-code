//! `serika voice …`: download the local speech model, check the microphone, and run speech
//! (from WAV files or the microphone) through the same pipeline the desktop app uses.

use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::Value;
use serika_runtime::voice::{self, Options, RecordingSink, VoiceHost};
use serika_runtime::{Error, Runtime};

const HELP: &str = "\
serika voice: local speech-to-text and instant voice commands

  serika voice status                  what is downloaded
  serika voice install [en|multi] [-y] download the speech engine and a model
  serika voice remove [all|engine|en|multi]
  serika voice devices                 list microphones
  serika voice mic-test [--device NAME]   open the microphone for under a second (audio is discarded)
  serika voice transcribe FILE.wav...  run WAV files through the pipeline
  serika voice listen [--seconds N]    transcribe the microphone

Options for transcribe and listen:
  --model en|multi     model (default en)
  --language CODE      language for the multilingual model (default: detect)
  --instant            instant commands (as with Pilot on)
  --game               game mode: every word is a command
  --fast               transcribe: do not pace files like a live microphone
  --json               print every event as JSON
  --model-dir DIR      try another sherpa-onnx model from a folder
  --press              listen: really press the keys (otherwise commands are only shown)
";

struct Args {
    rest: Vec<String>,
    flags: Vec<String>,
    values: Vec<(String, String)>,
}

impl Args {
    fn parse(raw: &[String]) -> Self {
        let takes_value = ["--model", "--language", "--seconds", "--device", "--model-dir", "--end-silence"];
        let mut out = Args { rest: Vec::new(), flags: Vec::new(), values: Vec::new() };
        let mut it = raw.iter();
        while let Some(arg) = it.next() {
            if takes_value.contains(&arg.as_str()) {
                out.values.push((arg.clone(), it.next().cloned().unwrap_or_default()));
            } else if arg.starts_with('-') {
                out.flags.push(arg.clone());
            } else {
                out.rest.push(arg.clone());
            }
        }
        out
    }
    fn flag(&self, name: &str) -> bool {
        self.flags.iter().any(|f| f == name)
    }
    fn value(&self, name: &str) -> Option<&str> {
        self.values.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }
    fn options(&self) -> Options {
        Options {
            model: self.value("--model").unwrap_or("en").to_string(),
            language: self.value("--language").unwrap_or("").to_string(),
            device: self.value("--device").unwrap_or("").to_string(),
            end_silence_ms: self.value("--end-silence").and_then(|v| v.parse().ok()).unwrap_or(700),
            instant: self.flag("--instant") || self.flag("--game"),
            game: self.flag("--game"),
            bindings: None,
            model_dir: self.value("--model-dir").map(PathBuf::from),
        }
    }
}

fn mb(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1_000_000.0)
}

fn err(text: impl Into<String>) -> Error {
    Error::msg(text.into())
}

pub async fn run(runtime: &Runtime, raw: Vec<String>) -> serika_runtime::Result<i32> {
    let args = Args::parse(&raw);
    let host = VoiceHost::new(runtime.paths.data_dir.clone());
    let command = args.rest.first().map(String::as_str).unwrap_or("status");
    match command {
        "status" => {
            let status = host.status();
            println!("speech engine: sherpa-onnx {} — {}", voice::ENGINE_VERSION, if status["engine"]["installed"].as_bool() == Some(true) { "downloaded" } else { "not downloaded" });
            for m in status["models"].as_array().into_iter().flatten() {
                println!(
                    "  {:6} {:13} {:>9}  {}",
                    m["id"].as_str().unwrap_or(""),
                    m["label"].as_str().unwrap_or(""),
                    mb(m["size"].as_u64().unwrap_or(0)),
                    if m["installed"].as_bool() == Some(true) { "downloaded".to_string() } else { format!("{} to download", mb(m["downloadSize"].as_u64().unwrap_or(0))) }
                );
            }
            println!("folder: {}", status["dir"].as_str().unwrap_or(""));
            Ok(0)
        }
        "install" => {
            let id = args.rest.get(1).map(String::as_str).unwrap_or("en");
            let spec = voice::model_spec(id).ok_or_else(|| err(format!("unknown model \"{id}\" (en or multi)")))?;
            let size = voice::download_size(&runtime.paths.data_dir, id);
            if size == 0 {
                println!("{} is already downloaded.", spec.label);
                return Ok(0);
            }
            println!("This downloads {} (the sherpa-onnx speech engine and the {} model) into", mb(size), spec.label);
            println!("{}. Speech is then recognised on this computer; no audio leaves it.", voice::voice_dir(&runtime.paths.data_dir).display());
            if !args.flag("-y") && !args.flag("--yes") {
                if !std::io::stdin().is_terminal() {
                    return Err(err("add --yes to download without asking"));
                }
                print!("Download now? [y/N] ");
                let _ = std::io::stdout().flush();
                let mut answer = String::new();
                let _ = std::io::stdin().read_line(&mut answer);
                if !answer.trim().eq_ignore_ascii_case("y") && !answer.trim().eq_ignore_ascii_case("yes") {
                    println!("Nothing downloaded.");
                    return Ok(1);
                }
            }
            host.set_listener(Arc::new(|event: Value| {
                if let (Some(done), Some(total)) = (event["done"].as_u64(), event["total"].as_u64()) {
                    eprint!("\r  {} of {}   ", mb(done), mb(total));
                }
            }));
            let started = std::time::Instant::now();
            host.install(id).await.map_err(err)?;
            eprintln!();
            println!("Downloaded and verified in {:.1} s.", started.elapsed().as_secs_f64());
            Ok(0)
        }
        "remove" => {
            let what = args.rest.get(1).map(String::as_str).unwrap_or("all");
            host.remove(what).map_err(err)?;
            println!("Deleted {what}.");
            Ok(0)
        }
        "devices" => {
            for (name, default) in voice::devices().map_err(err)? {
                println!("{}{}", name, if default { "  (default)" } else { "" });
            }
            Ok(0)
        }
        "mic-test" => {
            let device = args.value("--device").unwrap_or("").to_string();
            let report = tokio::task::spawn_blocking(move || voice::mic_test(&device, 800)).await.map_err(|e| err(e.to_string()))?.map_err(err)?;
            println!("{}", serde_json::to_string_pretty(&report).unwrap_or_default());
            Ok(0)
        }
        "transcribe" | "bench" => {
            let files: Vec<PathBuf> = args.rest.iter().skip(1).map(PathBuf::from).collect();
            if files.is_empty() {
                return Err(err("give one or more WAV files"));
            }
            let options = args.options();
            let realtime = !args.flag("--fast");
            let json = args.flag("--json");
            let mut finals_latency = Vec::new();
            let mut first_partial = Vec::new();
            let mut instant_latency = Vec::new();
            for file in &files {
                let samples = voice::read_wav(file).map_err(err)?;
                let events: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
                let sink_events = events.clone();
                host.set_listener(Arc::new(move |e: Value| {
                    if e["kind"] == "level" {
                        return;
                    }
                    if json {
                        println!("{e}");
                    }
                    sink_events.lock().unwrap().push(e);
                }));
                let sink = RecordingSink::default();
                let log = sink.log.clone();
                let h = host.clone();
                let opts = options.clone();
                tokio::task::spawn_blocking(move || h.run_samples(opts, samples, realtime, Box::new(sink)))
                    .await
                    .map_err(|e| err(e.to_string()))?
                    .map_err(err)?;
                let events = events.lock().unwrap().clone();
                let finals: Vec<&Value> = events.iter().filter(|e| e["kind"] == "final").collect();
                let instants: Vec<&Value> = events.iter().filter(|e| e["kind"] == "instant").collect();
                let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                for f in &finals {
                    let lat = f["latencyMs"].as_f64().unwrap_or(0.0);
                    finals_latency.push(lat);
                    if let Some(p) = f["firstPartialMs"].as_f64() {
                        first_partial.push(p);
                    }
                    if !json {
                        println!(
                            "{name}: \"{}\"  final {} ms after speech ended, first partial {} ms after it began{}",
                            f["text"].as_str().unwrap_or(""),
                            lat,
                            f["firstPartialMs"].as_f64().map(|v| v.to_string()).unwrap_or("-".into()),
                            match f["command"].as_str() {
                                Some(c) => format!("  [command: {c}]"),
                                None => String::new(),
                            }
                        );
                    }
                }
                // Instant commands: from the end of the utterance's speech to the key going down.
                for i in &instants {
                    let utt = i["utterance"].as_u64();
                    let end = finals.iter().find(|f| f["utterance"].as_u64() == utt).and_then(|f| f["speechEndMs"].as_f64());
                    let at = i["atMs"].as_f64().unwrap_or(0.0);
                    if let Some(end) = end {
                        instant_latency.push(at - end);
                    }
                    if !json {
                        println!(
                            "{name}:   instant {}  at {} ms ({} ms after the word ended)",
                            i["label"].as_str().unwrap_or(""),
                            at,
                            end.map(|e| (at - e).round().to_string()).unwrap_or("?".into())
                        );
                    }
                }
                if !json && options.instant {
                    let log = log.lock().unwrap();
                    if !log.is_empty() {
                        println!("{name}:   input (dry run): {}", log.join(", "));
                    }
                }
            }
            let stats = |label: &str, v: &mut Vec<f64>| {
                if v.is_empty() {
                    return;
                }
                v.sort_by(|a, b| a.partial_cmp(b).unwrap());
                let pct = |p: f64| v[((v.len() as f64 - 1.0) * p).round() as usize];
                println!("{label}: n={} median {:.0} ms, p90 {:.0} ms, min {:.0}, max {:.0}", v.len(), pct(0.5), pct(0.9), v[0], v[v.len() - 1]);
            };
            if files.len() > 1 || command == "bench" {
                stats("final text after end of speech", &mut finals_latency);
                stats("first partial after start of speech", &mut first_partial);
                stats("instant command after end of word", &mut instant_latency);
            }
            Ok(0)
        }
        "listen" => {
            let options = args.options();
            let seconds: u64 = args.value("--seconds").and_then(|s| s.parse().ok()).unwrap_or(30);
            let press = args.flag("--press");
            if options.instant && !press {
                println!("(instant commands are shown, not pressed; add --press to press them)");
            }
            host.set_listener(Arc::new(|e: Value| match e["kind"].as_str() {
                Some("partial") => {
                    eprint!("\r\x1b[2K… {}", e["text"].as_str().unwrap_or(""));
                }
                Some("final") => {
                    eprint!("\r\x1b[2K");
                    println!("{}  ({} ms)", e["text"].as_str().unwrap_or(""), e["latencyMs"]);
                }
                Some("instant") => eprintln!("\r\x1b[2K  ⚡ {}", e["label"].as_str().unwrap_or("")),
                Some("error") | Some("warning") => eprintln!("\r\x1b[2K{}", e["message"].as_str().unwrap_or("")),
                Some("state") if e["loading"] == true => eprintln!("loading the model…"),
                _ => {}
            }));
            // Without --press, commands are shown but nothing is pressed.
            let sink: Option<Box<dyn voice::InstantSink>> = if press { None } else { Some(Box::new(RecordingSink::default())) };
            let reply = host.start_with(options, sink).map_err(err)?;
            eprintln!("listening on {} for {seconds} s (Ctrl+C to stop)", reply["device"].as_str().unwrap_or("the microphone"));
            tokio::select! {
                _ = tokio::time::sleep(std::time::Duration::from_secs(seconds)) => {}
                _ = tokio::signal::ctrl_c() => {}
            }
            let h = host.clone();
            tokio::task::spawn_blocking(move || h.stop(true)).await.map_err(|e| err(e.to_string()))?;
            Ok(0)
        }
        "help" | "--help" | "-h" => {
            print!("{HELP}");
            Ok(0)
        }
        other => Err(err(format!("unknown voice command \"{other}\"\n\n{HELP}"))),
    }
}
