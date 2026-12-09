//! Local HTTP adapter for completed Jabfy replies, using one warm Kokoro engine.
use jabfy_tts::{GeneratedAudio, JabfyTts, TtsAssets};
use std::env;
use std::error::Error;
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use tiny_http::{Header, Method, Request, Response, Server};

const MAX_BYTES: u64 = 8192;

fn synthesize(engine: &mut JabfyTts, text: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    // The dependency's default tokenizer selects en-us. Use French phonemes for ff_siwis.
    let mut child = Command::new("espeak-ng")
        .args(["-q", "--ipa", "-v", "fr-fr", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    child
        .stdin
        .take()
        .ok_or("missing espeak stdin")?
        .write_all(text.as_bytes())?;
    let output = child.wait_with_output()?;
    if !output.status.success() {
        return Err("French phonemization failed".into());
    }
    let ipa = String::from_utf8(output.stdout)?;
    let mut samples = Vec::new();
    let mut rate = 24_000;
    // Keep each inference below Kokoro's 512-token window, including long replies.
    for line in ipa.lines() {
        let chars: Vec<char> = line.trim().chars().collect();
        let mut rest = chars.as_slice();
        while !rest.is_empty() {
            let end = if rest.len() <= 480 {
                rest.len()
            } else {
                rest[..480]
                    .iter()
                    .rposition(|c| c.is_whitespace())
                    .map_or(480, |i| i + 1)
            };
            let part: String = rest[..end].iter().collect();
            rest = &rest[end..];
            let audio = engine.synthesize_phonemes(&part)?;
            rate = audio.sample_rate;
            samples.extend(audio.samples);
            samples.resize(samples.len() + (rate / 10) as usize, 0.0);
        }
    }
    if samples.is_empty() {
        return Err("empty synthesis".into());
    }
    GeneratedAudio {
        duration_seconds: samples.len() as f32 / rate as f32,
        samples,
        sample_rate: rate,
    }
    .to_wav_bytes()
}

fn serve(mut req: Request, engine: &mut JabfyTts) -> std::io::Result<()> {
    if req.method() == &Method::Get && req.url() == "/health" {
        return req.respond(Response::from_string("ok"));
    }
    if req.method() != &Method::Post || req.url() != "/speech" {
        return req.respond(Response::empty(404));
    }
    let mut bytes = Vec::new();
    req.as_reader()
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_BYTES {
        return req.respond(Response::empty(413));
    }
    let text = match std::str::from_utf8(&bytes) {
        Ok(value) if !value.trim().is_empty() => value,
        _ => return req.respond(Response::empty(400)),
    };
    match synthesize(engine, text) {
        Ok(wav) => req.respond(
            Response::from_data(wav)
                .with_header(Header::from_bytes("Content-Type", "audio/wav").unwrap()),
        ),
        Err(error) => {
            eprintln!("Synthesis failed: {error}");
            req.respond(Response::empty(500))
        }
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let dir = env::var("JABFY_TTS_ASSETS")?;
    let assets = TtsAssets::new(
        format!("{dir}/model.onnx"),
        format!("{dir}/tokenizer.json"),
        format!("{dir}/ff_siwis.bin"),
    );
    let mut engine = JabfyTts::create(&assets)?;
    let bind = env::var("JABFY_TTS_BIND").unwrap_or_else(|_| "127.0.0.1:8091".into());
    let server = Server::http(&bind).map_err(|e| e.to_string())?;
    eprintln!("Jabfy TTS ready on {bind}");
    for request in server.incoming_requests() {
        if let Err(e) = serve(request, &mut engine) {
            eprintln!("Request failed: {e}");
        }
    }
    Ok(())
}
