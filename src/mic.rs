//! This computer's microphone, for agents in the sandbox (Claude Code's and Codex's voice
//! modes).
//!
//! The sandbox has no sound card. Its PulseAudio server takes its microphone from a pipe that
//! `promptscope-mic` (base.Dockerfile) fills: while a program there records, it asks for
//! `http://127.0.0.1:3128/mic`, which the relay passes to the intercept proxy and the proxy
//! hands here. The answer is the microphone as raw audio (16 kHz, mono, 16-bit little
//! endian) for as long as the request stays open. So the microphone is open only while an
//! agent listens, only when the user allowed it, and the window shows when it is.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{Method, Request, Response, StatusCode, header};
use bytes::Bytes;
use chrono::{DateTime, Utc};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::sync::Mutex;

use crate::proxy::{EventSink, ProxyEvent};

/// What the sandbox's pipe source expects (base.Dockerfile, pulse.pa).
pub const RATE: u32 = 16_000;
/// A refused request is reported at most this often (the sandbox asks again on each try).
const REFUSED_EVERY: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// An agent wanted the microphone, but the user has not allowed it.
    Refused {
        at: DateTime<Utc>,
    },
    /// The microphone is open for the sandbox.
    Started {
        at: DateTime<Utc>,
        device: String,
    },
    Stopped {
        at: DateTime<Utc>,
    },
    Failed {
        at: DateTime<Utc>,
        message: String,
    },
}

impl Event {
    pub fn at(&self) -> DateTime<Utc> {
        match self {
            Event::Refused { at }
            | Event::Started { at, .. }
            | Event::Stopped { at }
            | Event::Failed { at, .. } => *at,
        }
    }

    pub fn text(&self) -> String {
        match self {
            Event::Refused { .. } => "An agent in the sandbox wants the microphone. Turn on \"Let agents use my microphone\" to allow it.".into(),
            Event::Started { device, .. } => format!("The sandbox is listening ({device})."),
            Event::Stopped { .. } => "The sandbox stopped listening.".into(),
            Event::Failed { message, .. } => format!("Microphone: {message}"),
        }
    }
}

/// Whether the sandbox may use the microphone, and whether it does now. Shared by the
/// intercept proxy and the window.
pub struct Mic {
    allowed: AtomicBool,
    live: AtomicBool,
    last_refused: Mutex<Option<Instant>>,
}

impl Mic {
    pub fn new(allowed: bool) -> Arc<Self> {
        Arc::new(Self {
            allowed: AtomicBool::new(allowed),
            live: AtomicBool::new(false),
            last_refused: Mutex::new(None),
        })
    }

    /// Turning it off also ends a stream that is running.
    pub fn set_allowed(&self, on: bool) {
        self.allowed.store(on, Ordering::SeqCst);
    }

    pub fn allowed(&self) -> bool {
        self.allowed.load(Ordering::SeqCst)
    }

    /// The microphone is open for the sandbox right now.
    pub fn live(&self) -> bool {
        self.live.load(Ordering::SeqCst)
    }

    pub fn handle<B>(self: &Arc<Self>, req: &Request<B>, sink: &EventSink) -> Response<Body> {
        if req.method() != Method::GET {
            return status(StatusCode::METHOD_NOT_ALLOWED);
        }
        if !self.allowed() {
            let mut last = self.last_refused.lock().unwrap_or_else(|e| e.into_inner());
            if last.is_none_or(|t| t.elapsed() >= REFUSED_EVERY) {
                *last = Some(Instant::now());
                sink(ProxyEvent::Microphone(Event::Refused { at: Utc::now() }));
            }
            return status(StatusCode::FORBIDDEN);
        }
        // One listener at a time: the sandbox's feeder makes only one.
        if self.live.swap(true, Ordering::SeqCst) {
            return status(StatusCode::CONFLICT);
        }
        let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(64);
        let mic = self.clone();
        let sink = sink.clone();
        std::thread::spawn(move || {
            let result = capture(&mic, &tx, &sink);
            mic.live.store(false, Ordering::SeqCst);
            sink(ProxyEvent::Microphone(match result {
                Ok(()) => Event::Stopped { at: Utc::now() },
                Err(message) => Event::Failed {
                    at: Utc::now(),
                    message,
                },
            }));
        });
        let mut r = Response::new(Body::from_stream(
            tokio_stream::wrappers::ReceiverStream::new(rx),
        ));
        r.headers_mut().insert(
            header::CONTENT_TYPE,
            header::HeaderValue::from_static("audio/L16; rate=16000; channels=1"),
        );
        r.headers_mut().insert(
            header::CACHE_CONTROL,
            header::HeaderValue::from_static("no-store"),
        );
        r
    }
}

/// Whether a request that reached the intercept proxy is for this module.
pub fn is_mic_request<B>(req: &Request<B>) -> bool {
    req.uri().path() == "/mic" && crate::mcp::addressed_to_relay(req)
}

fn status(code: StatusCode) -> Response<Body> {
    let mut r = Response::new(Body::empty());
    *r.status_mut() = code;
    r
}

type Tx = tokio::sync::mpsc::Sender<Result<Bytes, std::io::Error>>;

/// Record from the default microphone into `tx` until the sandbox hangs up or the user turns
/// it off. The stream lives on this thread: on some systems it may not move between threads.
fn capture(mic: &Mic, tx: &Tx, sink: &EventSink) -> Result<(), String> {
    let host = cpal::default_host();
    let device = host
        .default_input_device()
        .ok_or("this computer has no microphone (or none is allowed for desktop apps)")?;
    let name = device
        .description()
        .map(|d| d.name().to_string())
        .unwrap_or_else(|_| "microphone".into());
    let config = device
        .default_input_config()
        .map_err(|e| format!("cannot use {name}: {e}"))?;
    let channels = config.channels().max(1) as usize;
    let rate = config.sample_rate();
    let failed = Arc::new(Mutex::new(None::<String>));
    let on_error = {
        let failed = failed.clone();
        move |e: cpal::Error| {
            *failed.lock().unwrap_or_else(|e| e.into_inner()) = Some(e.to_string());
        }
    };
    let stream = {
        let tx = tx.clone();
        let mut resampler = Resampler::new(rate, RATE);
        macro_rules! build {
            ($t:ty) => {
                device.build_input_stream::<$t, _, _>(
                    config.config(),
                    move |data: &[$t], _: &_| {
                        let mono = downmix(data, channels);
                        let out = resampler.push(&mono);
                        if !out.is_empty() {
                            // A full channel means the sandbox reads too slowly: drop, never block
                            // the audio thread.
                            let _ = tx.try_send(Ok(Bytes::from(to_le_bytes(&out))));
                        }
                    },
                    on_error,
                    None,
                )
            };
        }
        match config.sample_format() {
            cpal::SampleFormat::F32 => build!(f32),
            cpal::SampleFormat::I16 => build!(i16),
            cpal::SampleFormat::I32 => build!(i32),
            cpal::SampleFormat::U16 => build!(u16),
            cpal::SampleFormat::U8 => build!(u8),
            cpal::SampleFormat::I8 => build!(i8),
            f => {
                return Err(format!(
                    "{name} gives {f} samples, which PromptScope cannot read"
                ));
            }
        }
        .map_err(|e| format!("cannot open {name}: {e}"))?
    };
    stream
        .play()
        .map_err(|e| format!("cannot start {name}: {e}"))?;
    sink(ProxyEvent::Microphone(Event::Started {
        at: Utc::now(),
        device: name,
    }));
    while mic.allowed() && !tx.is_closed() {
        if let Some(e) = failed.lock().unwrap_or_else(|e| e.into_inner()).take() {
            return Err(e);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

/// The channels' average, as `f32` in -1..1.
fn downmix<T>(data: &[T], channels: usize) -> Vec<f32>
where
    T: cpal::Sample,
    f32: cpal::FromSample<T>,
{
    data.chunks(channels)
        .map(|frame| frame.iter().map(|s| s.to_sample::<f32>()).sum::<f32>() / frame.len() as f32)
        .collect()
}

/// From any rate to `to`: each output sample is the average of the input samples since the
/// last one (a rough low-pass, enough for speech), or the last value again when going up.
pub struct Resampler {
    step: f64,
    t: f64,
    sum: f32,
    n: u32,
    last: f32,
}

impl Resampler {
    pub fn new(from: u32, to: u32) -> Self {
        Self {
            step: from.max(1) as f64 / to.max(1) as f64,
            t: 0.0,
            sum: 0.0,
            n: 0,
            last: 0.0,
        }
    }

    pub fn push(&mut self, input: &[f32]) -> Vec<i16> {
        let mut out = Vec::with_capacity((input.len() as f64 / self.step) as usize + 1);
        for &x in input {
            self.sum += x;
            self.n += 1;
            self.t += 1.0;
            while self.t >= self.step {
                if self.n > 0 {
                    self.last = self.sum / self.n as f32;
                    self.sum = 0.0;
                    self.n = 0;
                }
                out.push((self.last.clamp(-1.0, 1.0) * i16::MAX as f32) as i16);
                self.t -= self.step;
            }
        }
        out
    }
}

fn to_le_bytes(samples: &[i16]) -> Vec<u8> {
    samples.iter().flat_map(|s| s.to_le_bytes()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resamples_48k_stereo_to_16k_mono() {
        let stereo: Vec<f32> = (0..4800).flat_map(|_| [0.5f32, 0.5]).collect();
        let mono = downmix(&stereo, 2);
        assert_eq!(mono.len(), 4800);
        let mut r = Resampler::new(48_000, RATE);
        let out = r.push(&mono);
        assert_eq!(out.len(), 1600);
        assert!(out.iter().all(|&s| s == (0.5 * i16::MAX as f32) as i16));
    }

    #[test]
    fn resampling_keeps_time_across_chunks() {
        let mut r = Resampler::new(44_100, RATE);
        let total: usize = (0..100).map(|_| r.push(&[0.0; 441]).len()).sum();
        // One second in, one second out (give or take a sample).
        assert!((15_999..=16_000).contains(&total), "{total}");
        let mut up = Resampler::new(8_000, RATE);
        assert_eq!(up.push(&[1.0; 800]).len(), 1600);
        assert_eq!(to_le_bytes(&[1, -2]), vec![1, 0, 0xfe, 0xff]);
    }

    #[test]
    fn integer_samples_downmix() {
        let m = downmix(&[i16::MAX, 0, i16::MIN, i16::MIN], 2);
        assert!((m[0] - 0.5).abs() < 0.01 && (m[1] + 1.0).abs() < 0.01);
    }

    #[test]
    fn refused_when_not_allowed_and_only_one_listener() {
        let events = Arc::new(Mutex::new(vec![]));
        let sink: EventSink = {
            let events = events.clone();
            Arc::new(move |e| events.lock().unwrap().push(e))
        };
        let mic = Mic::new(false);
        let req = Request::get("/mic").body(()).unwrap();
        assert!(is_mic_request(&req));
        assert_eq!(mic.handle(&req, &sink).status(), StatusCode::FORBIDDEN);
        assert_eq!(mic.handle(&req, &sink).status(), StatusCode::FORBIDDEN);
        // Reported once, not on every try.
        assert_eq!(events.lock().unwrap().len(), 1);
        mic.set_allowed(true);
        mic.live.store(true, Ordering::SeqCst);
        assert_eq!(mic.handle(&req, &sink).status(), StatusCode::CONFLICT);
        let post = Request::post("/mic").body(()).unwrap();
        assert_eq!(
            mic.handle(&post, &sink).status(),
            StatusCode::METHOD_NOT_ALLOWED
        );
        let elsewhere = Request::get("http://example.com/mic").body(()).unwrap();
        assert!(!is_mic_request(&elsewhere));
    }
}
