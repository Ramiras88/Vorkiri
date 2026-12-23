//! Sivryn's own audio engine, replacing WebRTC's audio device module so the
//! microphone chain and playback are under our control.
//!
//! ```text
//! mic ─ cpal ─ resample 48k ─ gain ─ HPF+AEC3 ─ noise filter ─ AGC2 ─ gate ─ LiveKit
//!                                       ▲
//! LiveKit ─ per-user volume ─ mixer ─ cpal ─ speakers/headset
//!           sounds, mic test ─┘   └─ far-end reference for AEC3
//! ```
//!
//! Device callbacks only touch lock-free ring buffers; processing and mixing
//! run on two dedicated threads that exist only while something needs them
//! (a call, the mic test, a sound).

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use futures::StreamExt;
use livekit::webrtc::audio_frame::AudioFrame;
use livekit::webrtc::audio_source::native::NativeAudioSource;
use livekit::webrtc::audio_stream::native::NativeAudioStream;
use ringbuf::HeapRb;
use ringbuf::traits::{Consumer, Observer, Producer, Split};

mod config;
pub(crate) mod dsp;
mod sounds;

pub use config::{AudioConfig, NoiseSuppression, VoiceMode};
use dsp::{FRAME, RATE};
pub use sounds::Sound;

/// Volume keys of local streams (video players) start with this.
pub const LOCAL_PREFIX: &str = "player:";

/// The same key format is used by the desktop sliders and the mixer.
pub fn volume_limit(key: &str) -> f32 {
    if key.starts_with(LOCAL_PREFIX) || key.ends_with(":screen") { 2.0 } else { 3.0 }
}

/// A non-finite multiplier must never reach the shared mix or the echo reference.
pub fn bounded_volume(key: &str, value: f32) -> f32 {
    if value.is_finite() { value.clamp(0.0, volume_limit(key)) } else { 1.0 }
}
/// Samples (stereo) in `ms` milliseconds.
const fn stereo_ms(ms: usize) -> usize {
    (RATE as usize / 1000) * ms * 2
}
/// A remote voice normally starts or restarts once this much is
/// buffered: enough to ride out network audio arriving unevenly. With 20 ms
/// every small hiccup ran it dry and cut the voice into pieces.
const PRIME_REMOTE_BUFFER: usize = stereo_ms(60);
/// Only the first returning batch within three mixer ticks may restart early.
const VOICE_RESTART_TICKS: u8 = 3;
const VOICE_RESTART_BUFFER: usize = stereo_ms(20);
/// Also shed excess voice latency after a full second above the normal cushion.
const VOICE_SURPLUS_TICKS: u8 = 100;
/// Above this the buffer is drained gently, one sample pair per 10 ms frame
/// (0.2 %, inaudible), so a sender whose clock runs a little fast doesn't
/// build up delay.
const DRIFT_REMOTE_BUFFER: usize = stereo_ms(120);
/// A backlog beyond this (after a stall) is cut back to the prime level.
const MAX_REMOTE_BUFFER: usize = stereo_ms(300);
/// Local streams (videos) start once this much is there.
const PRIME_LOCAL_BUFFER: usize = stereo_ms(20);
/// A remote voice louder than this (dBFS) counts as speaking. Senders only
/// transmit while their voice detection is open, so this is just above silence.
const SPEAKING_DB: f32 = -50.0;
/// Speaking lasts this many 10 ms frames past the last loud one.
const SPEAKING_HOLD_FRAMES: u32 = 25;
/// How much mixed audio waits for the output device.
const OUTPUT_TARGET: usize = (RATE as usize / 1000) * 30 * 2;
/// Voice activity hold time (frames of 10 ms).
const VOICE_HOLD_FRAMES: u32 = 30;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioDevice {
    pub id: String,
    pub name: String,
}

fn list(devices: Result<impl Iterator<Item = cpal::Device>, cpal::Error>) -> Vec<AudioDevice> {
    let Ok(devices) = devices else { return Vec::new() };
    devices
        .filter_map(|d| {
            let id = d.id().ok()?.to_string();
            let name = d.description().map(|desc| desc.name().to_owned()).unwrap_or_else(|_| d.to_string());
            Some(AudioDevice { id, name })
        })
        .collect()
}

pub fn input_devices() -> Vec<AudioDevice> {
    list(cpal::default_host().input_devices())
}

pub fn output_devices() -> Vec<AudioDevice> {
    list(cpal::default_host().output_devices())
}

fn choose_device<T>(id: Option<&str>, selected: Option<T>, default: impl FnOnce() -> Option<T>) -> Option<T> {
    if id.is_some() { selected } else { default() }
}
fn find_device(id: Option<&str>, input: bool) -> Option<cpal::Device> {
    let host = cpal::default_host();
    let by_id = id.and_then(|id| id.parse().ok()).and_then(|id| host.device_by_id(&id));
    choose_device(id, by_id, || if input { host.default_input_device() } else { host.default_output_device() })
}

fn push_remote_pcm(buf: &mut VecDeque<f32>, samples: &[i16], voice: bool) {
    let samples = if voice {
        // If the mixer stalls, retain the newest stereo PCM within the
        // preallocated capacity. Leave the actual latency cutback to mix_frame.
        let cap = MAX_REMOTE_BUFFER * 2;
        let samples = &samples[samples.len().saturating_sub(cap)..];
        let excess = (buf.len() + samples.len()).saturating_sub(cap);
        if excess > 0 {
            buf.drain(..excess);
        }
        samples
    } else if buf.len() < MAX_REMOTE_BUFFER * 4 {
        samples
    } else {
        return;
    };
    buf.extend(samples.iter().map(|&s| s as f32 / 32768.0));
}

#[derive(Default)]
struct VoiceTiming {
    restart_ticks: u8,
    rebuilding: bool,
    surplus_ticks: u8,
    pending_ticks: usize,
}

impl VoiceTiming {
    fn prime(&mut self, buf: &mut VecDeque<f32>, primed: bool) -> usize {
        // A fragment too small to start must not prefix a later utterance.
        if !primed && !buf.is_empty() && buf.len() < PRIME_REMOTE_BUFFER {
            self.pending_ticks += 1;
            if self.pending_ticks >= MAX_REMOTE_BUFFER / (FRAME * 2) {
                buf.clear();
                self.pending_ticks = 0;
            }
        } else {
            self.pending_ticks = 0;
        }
        let queued = buf.len();
        self.surplus_ticks = if queued > PRIME_REMOTE_BUFFER { self.surplus_ticks.saturating_add(1) } else { 0 };
        if queued >= PRIME_REMOTE_BUFFER {
            self.rebuilding = false;
            self.restart_ticks = 0;
        } else if self.restart_ticks > 0 {
            if queued == 0 {
                self.restart_ticks -= 1;
            } else {
                // One chance per full cushion. A trickle of single frames or a
                // failed early restart must not turn into repeated short gaps.
                self.restart_ticks = 0;
                self.rebuilding = true;
                return VOICE_RESTART_BUFFER;
            }
        }
        PRIME_REMOTE_BUFFER
    }
}

/// One remote audio track (a microphone or a screen share's audio).
struct Remote {
    track_sid: String,
    /// Volume key: the participant identity, plus `:screen` for share audio.
    volume_key: String,
    buffer: Arc<Mutex<VecDeque<f32>>>,
    primed: bool,
    timing: VoiceTiming,
    /// Feeds `buffer` from a LiveKit track; `None` for local streams.
    task: Option<tokio::task::JoinHandle<()>>,
    /// The participant whose voice this is (microphone tracks only).
    speaker: Option<String>,
    /// Frames the speaking state still lasts.
    speaking_hold: u32,
    /// Times the buffer ran dry or was cut back, reported now and then.
    underruns: u32,
    cutbacks: u32,
}

impl Remote {
    /// A stream produced locally (a video's sound).
    fn local(key: &str, buffer: Arc<Mutex<VecDeque<f32>>>) -> Self {
        Remote {
            track_sid: key.to_owned(),
            volume_key: key.to_owned(),
            buffer,
            primed: false,
            timing: VoiceTiming::default(),
            task: None,
            speaker: None,
            speaking_hold: 0,
            underruns: 0,
            cutbacks: 0,
        }
    }
}

struct Inner {
    config: Mutex<AudioConfig>,
    config_version: AtomicU64,
    muted: AtomicBool,
    deafened: AtomicBool,
    push_to_talk: AtomicBool,
    input_failed: AtomicBool,
    output_failed: AtomicBool,
    mic_test: AtomicBool,
    in_call: AtomicBool,
    /// Processed microphone level in dBFS (f32 bits), for meters.
    level: AtomicU32,
    transmitting: AtomicBool,
    /// Participants whose voice is playing right now (from the mixer).
    speaking: Mutex<Vec<String>>,
    mic: Mutex<Option<NativeAudioSource>>,
    remotes: Mutex<Vec<Remote>>,
    volumes: Mutex<HashMap<String, f32>>,
    sounds: Mutex<Vec<(Arc<[f32]>, usize)>>,
    /// Mic test: processed microphone audio played back to the user.
    monitor: Mutex<VecDeque<f32>>,
    /// Shared by capture (near end) and playout (far end reference).
    echo: Mutex<sonora::AudioProcessing>,
    capture_running: AtomicBool,
    playout_running: AtomicBool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panicked audio thread must not take the whole engine down with it.
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Inner {
    fn capture_wanted(&self) -> bool {
        lock(&self.mic).is_some() || self.mic_test.load(Ordering::Relaxed)
    }

    fn playout_wanted(&self) -> bool {
        self.in_call.load(Ordering::Relaxed)
            || self.mic_test.load(Ordering::Relaxed)
            || !lock(&self.remotes).is_empty()
            || !lock(&self.sounds).is_empty()
    }
}

/// Handle to the process-wide audio engine. Cheap to clone.
#[derive(Clone)]
pub struct AudioEngine {
    inner: Arc<Inner>,
}

impl AudioEngine {
    pub fn new(config: AudioConfig) -> Self {
        let echo = dsp::echo_canceller(config.echo_cancellation);
        Self {
            inner: Arc::new(Inner {
                config: Mutex::new(config),
                config_version: AtomicU64::new(0),
                muted: AtomicBool::new(false),
                deafened: AtomicBool::new(false),
                push_to_talk: AtomicBool::new(false),
                input_failed: AtomicBool::new(false),
                output_failed: AtomicBool::new(false),
                mic_test: AtomicBool::new(false),
                in_call: AtomicBool::new(false),
                level: AtomicU32::new((-100.0f32).to_bits()),
                transmitting: AtomicBool::new(false),
                speaking: Mutex::new(Vec::new()),
                mic: Mutex::new(None),
                remotes: Mutex::new(Vec::new()),
                volumes: Mutex::new(HashMap::new()),
                sounds: Mutex::new(Vec::new()),
                monitor: Mutex::new(VecDeque::new()),
                echo: Mutex::new(echo),
                capture_running: AtomicBool::new(false),
                playout_running: AtomicBool::new(false),
            }),
        }
    }

    pub fn config(&self) -> AudioConfig {
        lock(&self.inner.config).clone()
    }

    /// Applies new settings; running streams pick them up within 10 ms
    /// (device changes reopen the stream).
    pub fn set_config(&self, config: AudioConfig) {
        *lock(&self.inner.config) = config;
        self.inner.config_version.fetch_add(1, Ordering::Relaxed);
    }

    pub fn device_failures(&self) -> (bool, bool) {
        (self.inner.input_failed.load(Ordering::Relaxed), self.inner.output_failed.load(Ordering::Relaxed))
    }
    pub fn set_muted(&self, muted: bool) {
        self.inner.muted.store(muted, Ordering::Relaxed);
    }

    pub fn set_deafened(&self, deafened: bool) {
        self.inner.deafened.store(deafened, Ordering::Relaxed);
    }

    pub fn set_push_to_talk(&self, pressed: bool) {
        self.inner.push_to_talk.store(pressed, Ordering::Relaxed);
    }

    /// Voice: 0–300%. Screen audio and local players: 0–200%.
    pub fn set_volume(&self, key: &str, volume: f32) {
        lock(&self.inner.volumes).insert(key.to_owned(), bounded_volume(key, volume));
    }

    /// Replaces the participant volumes; players keep theirs.
    pub fn set_volumes(&self, mut volumes: HashMap<String, f32>) {
        volumes.retain(|key, value| {
            *value = bounded_volume(key, *value);
            !key.starts_with(LOCAL_PREFIX)
        });
        let mut current = lock(&self.inner.volumes);
        current.retain(|k, _| k.starts_with(LOCAL_PREFIX));
        current.extend(volumes);
    }

    /// Processed microphone level in dBFS, for meters.
    pub fn level_db(&self) -> f32 {
        f32::from_bits(self.inner.level.load(Ordering::Relaxed))
    }

    /// Whether the microphone is currently sending voice.
    pub fn transmitting(&self) -> bool {
        self.inner.transmitting.load(Ordering::Relaxed)
    }

    /// Participants whose voice is playing right now. Taken from the audio
    /// itself, so it follows speech without the server's delay.
    pub fn speaking(&self) -> Vec<String> {
        lock(&self.inner.speaking).clone()
    }

    /// Mic test: runs the full chain and plays it back to the user.
    pub fn set_mic_test(&self, on: bool) {
        self.inner.mic_test.store(on, Ordering::Release);
        if !on {
            lock(&self.inner.monitor).clear();
        }
        self.ensure_threads();
    }

    pub fn play(&self, sound: Sound) {
        if !lock(&self.inner.config).sounds {
            return;
        }
        lock(&self.inner.sounds).push((sounds::samples(sound), 0));
        self.ensure_threads();
    }

    pub(crate) fn set_in_call(&self, in_call: bool) {
        self.inner.in_call.store(in_call, Ordering::Relaxed);
        if !in_call {
            self.inner.transmitting.store(false, Ordering::Relaxed);
        }
        self.ensure_threads();
    }

    pub(crate) fn attach_microphone(&self, source: Option<NativeAudioSource>) {
        *lock(&self.inner.mic) = source;
        self.ensure_threads();
    }

    /// Starts playing a remote track; `speaker` is the participant for a
    /// microphone track. Must be called inside the Tokio runtime.
    pub(crate) fn add_remote(
        &self,
        track_sid: String,
        volume_key: String,
        speaker: Option<String>,
        mut stream: NativeAudioStream,
    ) {
        let buffer = Arc::new(Mutex::new(VecDeque::with_capacity(MAX_REMOTE_BUFFER * 2)));
        let sink = buffer.clone();
        let sid = track_sid.clone();
        let voice = speaker.is_some();
        let task = tokio::spawn(async move {
            let mut first = true;
            while let Some(frame) = stream.next().await {
                if first {
                    tracing::info!(track = %sid, rate = frame.sample_rate, channels = frame.num_channels, "first remote audio frame");
                    first = false;
                }
                push_remote_pcm(&mut lock(&sink), &frame.data, voice);
            }
        });
        let mut remotes = lock(&self.inner.remotes);
        remotes.retain(|r| {
            let keep = r.track_sid != track_sid;
            if !keep && let Some(task) = &r.task {
                task.abort();
            }
            keep
        });
        remotes.push(Remote {
            track_sid,
            volume_key,
            buffer,
            primed: false,
            timing: VoiceTiming::default(),
            task: Some(task),
            speaker,
            speaking_hold: 0,
            underruns: 0,
            cutbacks: 0,
        });
        drop(remotes);
        self.ensure_threads();
    }

    /// Plays audio produced locally (a video in the chat): push interleaved
    /// 48 kHz stereo samples into the returned buffer. Remove it with
    /// [`AudioEngine::remove_local_stream`].
    pub fn add_local_stream(&self, key: &str) -> Arc<Mutex<VecDeque<f32>>> {
        let buffer = Arc::new(Mutex::new(VecDeque::new()));
        lock(&self.inner.remotes).push(Remote::local(key, buffer.clone()));
        self.ensure_threads();
        buffer
    }

    pub fn remove_local_stream(&self, key: &str) {
        self.remove_remote(key);
    }

    pub(crate) fn remove_remote(&self, track_sid: &str) {
        lock(&self.inner.remotes).retain(|r| {
            let keep = r.track_sid != track_sid;
            if !keep && let Some(task) = &r.task {
                task.abort();
            }
            keep
        });
    }

    pub(crate) fn clear_remotes(&self) {
        for r in lock(&self.inner.remotes).drain(..) {
            if let Some(task) = &r.task {
                task.abort();
            }
        }
    }

    fn ensure_threads(&self) {
        let inner = &self.inner;
        if inner.capture_wanted() && !inner.capture_running.swap(true, Ordering::AcqRel) {
            let inner = inner.clone();
            spawn_named("sivryn-audio-capture", move || {
                supervise(&inner, &inner.capture_running, Inner::capture_wanted, run_capture)
            });
        }
        if inner.playout_wanted() && !inner.playout_running.swap(true, Ordering::AcqRel) {
            let inner = inner.clone();
            spawn_named("sivryn-audio-playout", move || {
                supervise(&inner, &inner.playout_running, Inner::playout_wanted, run_playout)
            });
        }
    }
}

fn spawn_named(name: &str, f: impl FnOnce() + Send + 'static) {
    if let Err(e) = std::thread::Builder::new().name(name.into()).spawn(f) {
        tracing::error!(error = %e, name, "could not start audio thread");
    }
}

/// Runs `body` while `wanted`, without losing a wake-up that races with the
/// thread deciding to exit.
fn supervise(inner: &Arc<Inner>, running: &AtomicBool, wanted: fn(&Inner) -> bool, body: fn(&Arc<Inner>)) {
    loop {
        body(inner);
        running.store(false, Ordering::Release);
        if !wanted(inner) || running.swap(true, Ordering::AcqRel) {
            return;
        }
    }
}

// --- Capture ---------------------------------------------------------------

/// Whether a stream error means the stream must be reopened. Buffer
/// over/underruns (reported since cpal 0.18) are momentary glitches.
fn stream_broken(e: &cpal::Error) -> bool {
    !matches!(e.kind(), cpal::ErrorKind::Xrun | cpal::ErrorKind::RealtimeDenied)
}

struct InputStream {
    _stream: cpal::Stream,
    samples: ringbuf::HeapCons<f32>,
    failed: Arc<AtomicBool>,
    resampler: dsp::Resampler48,
}

fn open_input(device_id: Option<&str>) -> Result<InputStream, String> {
    let device = find_device(device_id, true).ok_or("no microphone found")?;
    let supported = device.default_input_config().map_err(|e| e.to_string())?;
    let channels = supported.channels() as usize;
    let rate = supported.sample_rate();
    let config: cpal::StreamConfig = supported.config();

    let (mut producer, consumer) = HeapRb::<f32>::new(rate as usize).split();
    let failed = Arc::new(AtomicBool::new(false));
    let on_error = {
        let failed = failed.clone();
        move |e: cpal::Error| {
            if stream_broken(&e) {
                tracing::warn!(error = %e, "microphone stream error");
                failed.store(true, Ordering::Relaxed);
            }
        }
    };
    let waker = std::thread::current();

    macro_rules! build {
        ($t:ty, $to_f32:expr) => {
            device.build_input_stream::<$t, _, _>(
                config,
                move |data: &[$t], _| {
                    // Downmix to mono: voice needs one channel.
                    for frame in data.chunks_exact(channels) {
                        let sum: f32 = frame.iter().map(|&s| $to_f32(s)).sum();
                        let _ = producer.try_push(sum / channels as f32);
                    }
                    waker.unpark();
                },
                on_error,
                None,
            )
        };
    }
    let stream = match supported.sample_format() {
        cpal::SampleFormat::F32 => build!(f32, |s: f32| s),
        cpal::SampleFormat::I16 => build!(i16, |s: i16| s as f32 / 32768.0),
        cpal::SampleFormat::I32 => build!(i32, |s: i32| s as f32 / 2_147_483_648.0),
        cpal::SampleFormat::U16 => build!(u16, |s: u16| (s as f32 - 32768.0) / 32768.0),
        other => return Err(format!("unsupported microphone sample format {other:?}")),
    }
    .map_err(|e| e.to_string())?;
    stream.play().map_err(|e| e.to_string())?;
    tracing::info!(name = %device, rate, channels, "microphone opened");
    Ok(InputStream { _stream: stream, samples: consumer, failed, resampler: dsp::Resampler48::new(rate) })
}

struct CaptureChain {
    config: AudioConfig,
    denoiser_kind: Option<NoiseSuppression>,
    denoiser: dsp::Denoiser,
    detector: dsp::SpeechDetector,
    agc: sonora::AudioProcessing,
    gate: dsp::Gate,
    monitor_tail: u32,
    previous_mode: Option<VoiceMode>,
    echo_enabled: Option<bool>,
}

fn run_capture(inner: &Arc<Inner>) {
    raise_thread_priority();
    let mut version = u64::MAX;
    let mut input: Option<InputStream> = None;
    let mut input_device: Option<Option<String>> = None;
    let mut retry_at = Instant::now();
    let mut chain = CaptureChain {
        config: AudioConfig::default(),
        denoiser_kind: None,
        denoiser: dsp::Denoiser::Off,
        detector: dsp::SpeechDetector::new(),
        agc: dsp::auto_gain(),
        gate: dsp::Gate::new(),
        monitor_tail: 0,
        previous_mode: None,
        echo_enabled: None,
    };
    let mut raw = Vec::new();
    let mut pcm = Vec::new();

    while inner.capture_wanted() {
        let v = inner.config_version.load(Ordering::Relaxed);
        if v != version {
            version = v;
            chain.config = lock(&inner.config).clone();
            if chain.denoiser_kind != Some(chain.config.noise_suppression) {
                chain.denoiser = dsp::Denoiser::new(chain.config.noise_suppression);
                chain.denoiser_kind = Some(chain.config.noise_suppression);
            }
            if chain.echo_enabled != Some(chain.config.echo_cancellation) {
                *lock(&inner.echo) = dsp::echo_canceller(chain.config.echo_cancellation);
                chain.echo_enabled = Some(chain.config.echo_cancellation);
            }
            if input_device.as_ref() != Some(&chain.config.input_device) {
                input = None;
            }
        }

        if input.as_ref().is_some_and(|i| i.failed.load(Ordering::Relaxed)) {
            input = None;
        }
        if input.is_none() {
            chain.gate = dsp::Gate::new();
            pcm.clear();
            inner.level.store((-100.0f32).to_bits(), Ordering::Relaxed);
            inner.transmitting.store(false, Ordering::Relaxed);
        }
        if input.is_none() && Instant::now() >= retry_at {
            match open_input(chain.config.input_device.as_deref()) {
                Ok(stream) => {
                    input = Some(stream);
                    inner.input_failed.store(false, Ordering::Relaxed);
                    input_device = Some(chain.config.input_device.clone());
                }
                Err(e) => {
                    inner.input_failed.store(true, Ordering::Relaxed);
                    tracing::warn!(error = %e, "could not open microphone; retrying");
                    retry_at = Instant::now() + Duration::from_secs(2);
                }
            }
        }

        std::thread::park_timeout(Duration::from_millis(5));
        if let Some(input) = &mut input {
            raw.resize(input.samples.occupied_len(), 0.0);
            let n = input.samples.pop_slice(&mut raw);
            input.resampler.process(&raw[..n], &mut pcm);
        }
        let mut offset = 0;
        while pcm.len() - offset >= FRAME {
            let mut frame = [0.0f32; FRAME];
            frame.copy_from_slice(&pcm[offset..offset + FRAME]);
            offset += FRAME;
            process_frame(inner, &mut chain, &mut frame);
        }
        pcm.drain(..offset);
    }
    inner.input_failed.store(false, Ordering::Relaxed);
    inner.transmitting.store(false, Ordering::Relaxed);
    inner.level.store((-100.0f32).to_bits(), Ordering::Relaxed);
}

fn process_frame(inner: &Inner, chain: &mut CaptureChain, frame: &mut [f32; FRAME]) {
    let config = &chain.config;
    for s in frame.iter_mut() {
        *s *= config.input_volume;
    }
    let input = *frame;
    let _ = lock(&inner.echo).process_capture_f32(&[&input], &mut [&mut frame[..]]);

    let speech = chain.detector.process(frame);
    chain.denoiser.process(frame, chain.detector.denoised());
    if config.auto_gain {
        let input = *frame;
        let _ = chain.agc.process_capture_f32(&[&input], &mut [&mut frame[..]]);
    }
    let level = dsp::level_db(frame);
    inner.level.store(level.to_bits(), Ordering::Relaxed);

    if chain.previous_mode.replace(config.voice_mode) != Some(config.voice_mode) {
        chain.gate = dsp::Gate::new();
    }
    let (want, hold) = match config.voice_mode {
        VoiceMode::VoiceActivity if config.auto_sensitivity => {
            // Hysteresis: start on clear speech, keep going through softer parts.
            let threshold = if chain.gate.is_open() { 0.4 } else { 0.75 };
            (speech > threshold, VOICE_HOLD_FRAMES)
        }
        VoiceMode::VoiceActivity => (level > config.sensitivity_db, VOICE_HOLD_FRAMES),
        VoiceMode::PushToTalk => (inner.push_to_talk.load(Ordering::Relaxed), config.ptt_release_ms / 10),
    };
    let testing = inner.mic_test.load(Ordering::Acquire);
    let blocked = inner.muted.load(Ordering::Relaxed) || inner.deafened.load(Ordering::Relaxed);
    // Never use the speech hold or a fade for a privacy cut. Discard the
    // buffered tail of the monitor and denoiser before going live again.
    if testing {
        chain.monitor_tail = 50;
    }
    let private = testing || chain.monitor_tail > 0;
    if !testing {
        chain.monitor_tail = chain.monitor_tail.saturating_sub(1);
    }
    if blocked || private {
        chain.gate = dsp::Gate::new();
        if testing && !inner.deafened.load(Ordering::Relaxed) {
            let mut monitor = lock(&inner.monitor);
            if inner.mic_test.load(Ordering::Acquire) {
                if monitor.len() >= FRAME * 10 {
                    monitor.drain(..FRAME);
                }
                monitor.extend(frame.iter());
            }
        }
        frame.fill(0.0);
    } else {
        chain.gate.update(want, hold);
        chain.gate.apply(frame);
    }
    inner.transmitting.store(chain.gate.is_open(), Ordering::Relaxed);

    let mic = lock(&inner.mic).clone();
    if let Some(source) = mic {
        let data: Vec<i16> = frame.iter().map(|&s| dsp::to_i16(s)).collect();
        let audio =
            AudioFrame { data: data.into(), sample_rate: RATE, num_channels: 1, samples_per_channel: FRAME as u32 };
        if let Err(e) = futures::executor::block_on(source.capture_frame(&audio)) {
            tracing::trace!(error = %e, "dropped microphone frame");
        }
    }
}

// --- Playout ---------------------------------------------------------------

struct OutputStream {
    _stream: cpal::Stream,
    samples: ringbuf::HeapProd<f32>,
    failed: Arc<AtomicBool>,
}

fn open_output(device_id: Option<&str>) -> Result<OutputStream, String> {
    let device = find_device(device_id, false).ok_or("no speakers or headset found")?;
    let channels = device.default_output_config().map(|c| c.channels()).unwrap_or(2).max(1);
    // WASAPI converts the sample rate for output streams, so mixing always
    // happens at 48 kHz stereo.
    let config = cpal::StreamConfig { channels, sample_rate: RATE, buffer_size: cpal::BufferSize::Default };
    let (producer, mut consumer) = HeapRb::<f32>::new(RATE as usize).split();
    let failed = Arc::new(AtomicBool::new(false));
    let on_error = {
        let failed = failed.clone();
        move |e: cpal::Error| {
            if stream_broken(&e) {
                tracing::warn!(error = %e, "speaker stream error");
                failed.store(true, Ordering::Relaxed);
            }
        }
    };
    let out_channels = channels as usize;
    let stream = device
        .build_output_stream::<f32, _, _>(
            config,
            move |data: &mut [f32], _| {
                for frame in data.chunks_exact_mut(out_channels) {
                    let (l, r) = if consumer.occupied_len() >= 2 {
                        (consumer.try_pop().unwrap_or(0.0), consumer.try_pop().unwrap_or(0.0))
                    } else {
                        (0.0, 0.0)
                    };
                    if out_channels == 1 {
                        frame[0] = (l + r) * 0.5;
                    } else {
                        frame[0] = l;
                        frame[1] = r;
                        frame[2..].fill(0.0);
                    }
                }
            },
            on_error,
            None,
        )
        .map_err(|e| e.to_string())?;
    stream.play().map_err(|e| e.to_string())?;
    tracing::info!(name = %device, channels, "audio output opened");
    Ok(OutputStream { _stream: stream, samples: producer, failed })
}

fn run_playout(inner: &Arc<Inner>) {
    let mut version = u64::MAX;
    let mut config = AudioConfig::default();
    let mut output: Option<OutputStream> = None;
    let mut output_device: Option<Option<String>> = None;
    let mut retry_at = Instant::now();
    let mut idle_since: Option<Instant> = None;
    let mut mix = [0.0f32; FRAME * 2];
    let mut reported = Instant::now();
    raise_thread_priority();

    loop {
        // Stay open a while after the last sound: opening and closing the
        // device for every short sound made some drivers click.
        if inner.playout_wanted() {
            idle_since = None;
        } else if idle_since.get_or_insert_with(Instant::now).elapsed() > Duration::from_secs(20) {
            break;
        }

        let v = inner.config_version.load(Ordering::Relaxed);
        if v != version {
            version = v;
            config = lock(&inner.config).clone();
            if output_device.as_ref() != Some(&config.output_device) {
                output = None;
            }
        }
        if output.as_ref().is_some_and(|o| o.failed.load(Ordering::Relaxed)) {
            output = None;
        }
        if output.is_none() && Instant::now() >= retry_at {
            match open_output(config.output_device.as_deref()) {
                Ok(mut stream) => {
                    // A little silence first, so the device settles before a sound starts.
                    let silence = [0.0f32; FRAME * 2];
                    for _ in 0..3 {
                        stream.samples.push_slice(&silence);
                    }
                    output = Some(stream);
                    inner.output_failed.store(false, Ordering::Relaxed);
                    output_device = Some(config.output_device.clone());
                }
                Err(e) => {
                    inner.output_failed.store(true, Ordering::Relaxed);
                    tracing::warn!(error = %e, "could not open audio output; retrying");
                    retry_at = Instant::now() + Duration::from_secs(2);
                }
            }
        }

        match &mut output {
            Some(out) => {
                while out.samples.occupied_len() < OUTPUT_TARGET && out.samples.vacant_len() >= mix.len() {
                    mix_frame(inner, &config, &mut mix);
                    out.samples.push_slice(&mix);
                }
            }
            // Without a device, keep consuming so buffers don't pile up.
            None => mix_frame(inner, &config, &mut mix),
        }
        if reported.elapsed() > Duration::from_secs(30) {
            reported = Instant::now();
            report_glitches(inner);
        }
        std::thread::sleep(Duration::from_millis(3));
    }
    inner.output_failed.store(false, Ordering::Relaxed);
}

/// Logs remote voices that ran dry or had to be cut back lately (choppy
/// audio comes from the network or the sender then, not from playback).
fn report_glitches(inner: &Inner) {
    for remote in lock(&inner.remotes).iter_mut().filter(|r| r.underruns + r.cutbacks > 0) {
        tracing::info!(
            track = %remote.track_sid,
            underruns = remote.underruns,
            cutbacks = remote.cutbacks,
            "remote audio glitches in the last 30 s"
        );
        remote.underruns = 0;
        remote.cutbacks = 0;
    }
}

/// Audio threads must run on time even while the UI or a video keeps the
/// CPU busy; late ones are heard as crackles and gaps.
fn raise_thread_priority() {
    #[cfg(windows)]
    {
        use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
        // SAFETY: changes only the calling thread's priority.
        if let Err(e) = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) } {
            tracing::debug!(error = %e, "could not raise audio thread priority");
        }
    }
}

fn mix_frame(inner: &Inner, config: &AudioConfig, mix: &mut [f32; FRAME * 2]) {
    mix.fill(0.0);
    let master = config.output_volume;

    // Remote audio keeps flowing while deafened (only not heard), so the
    // speaking indicators still work and no backlog builds up.
    let deafened = inner.deafened.load(Ordering::Relaxed);
    let volumes = lock(&inner.volumes).clone();
    let mut speaking = Vec::new();
    for remote in lock(&inner.remotes).iter_mut() {
        let live = remote.task.is_some();
        let mut buf = lock(&remote.buffer);
        let mut energy = 0.0f32;
        let mut played = 0usize;
        let voice = live && remote.speaker.is_some();
        let prime = if !live {
            PRIME_LOCAL_BUFFER
        } else if voice {
            remote.timing.prime(&mut buf, remote.primed)
        } else {
            PRIME_REMOTE_BUFFER
        };
        if remote.primed || buf.len() >= prime {
            remote.primed = true;
            // Live audio keeps its delay in check. Local streams (videos) are
            // paced by their player and arrive in big blocks, which this
            // would cut to pieces.
            if live && buf.len() > MAX_REMOTE_BUFFER {
                let excess = (buf.len() - PRIME_REMOTE_BUFFER) & !1;
                buf.drain(..excess);
                remote.cutbacks += 1;
            } else if live && (buf.len() > DRIFT_REMOTE_BUFFER || remote.timing.surplus_ticks >= VOICE_SURPLUS_TICKS) {
                buf.drain(..2);
            }
            let volume = master * volumes.get(&remote.volume_key).copied().unwrap_or(1.0);
            for out in mix.iter_mut() {
                match buf.pop_front() {
                    Some(s) => {
                        energy += s * s;
                        played += 1;
                        if !deafened {
                            *out += s * volume;
                        }
                    }
                    None => {
                        remote.primed = false;
                        if voice && !remote.timing.rebuilding {
                            remote.timing.restart_ticks = VOICE_RESTART_TICKS;
                        }
                        if live {
                            remote.underruns += 1;
                        }
                        break;
                    }
                }
            }
        }
        drop(buf);
        if let Some(speaker) = &remote.speaker {
            let level = if played == 0 { -100.0 } else { 10.0 * (energy / played as f32).max(1e-10).log10() };
            if level > SPEAKING_DB {
                remote.speaking_hold = SPEAKING_HOLD_FRAMES;
            } else {
                remote.speaking_hold = remote.speaking_hold.saturating_sub(1);
            }
            if remote.speaking_hold > 0 && !speaking.contains(speaker) {
                speaking.push(speaker.clone());
            }
        }
    }
    {
        let mut current = lock(&inner.speaking);
        if *current != speaking {
            *current = speaking;
        }
    }

    if inner.mic_test.load(Ordering::Relaxed) {
        let mut monitor = lock(&inner.monitor);
        if deafened {
            monitor.clear();
        }
        for pair in mix.as_chunks_mut::<2>().0 {
            let s = monitor.pop_front().unwrap_or(0.0) * master;
            pair[0] += s;
            pair[1] += s;
        }
    }

    {
        let mut sounds = lock(&inner.sounds);
        let volume = master.min(1.0);
        for (samples, pos) in sounds.iter_mut() {
            for pair in mix.as_chunks_mut::<2>().0 {
                let Some(&s) = samples.get(*pos) else { break };
                pair[0] += s * volume;
                pair[1] += s * volume;
                *pos += 1;
            }
        }
        sounds.retain(|(samples, pos)| *pos < samples.len());
    }

    for s in mix.iter_mut() {
        *s = dsp::soft_clip(*s);
    }

    // What the speakers play is what AEC3 must remove from the microphone.
    let mut reference = [0.0f32; FRAME];
    for (r, pair) in reference.iter_mut().zip(mix.as_chunks::<2>().0) {
        *r = (pair[0] + pair[1]) * 0.5;
    }
    let input = reference;
    let _ = lock(&inner.echo).process_render_f32(&[&input], &mut [&mut reference[..]]);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn audio9_chain() -> CaptureChain {
        CaptureChain {
            config: AudioConfig {
                auto_gain: false,
                auto_sensitivity: false,
                sensitivity_db: -50.0,
                ..Default::default()
            },
            denoiser_kind: None,
            denoiser: dsp::Denoiser::Off,
            detector: dsp::SpeechDetector::new(),
            agc: dsp::auto_gain(),
            gate: dsp::Gate::new(),
            monitor_tail: 0,
            previous_mode: None,
            echo_enabled: None,
        }
    }
    fn audio9_tone() -> [f32; FRAME] {
        std::array::from_fn(|i| 0.2 * (i as f32 * std::f32::consts::TAU / 80.).sin())
    }
    #[test]
    fn audio9_mute_stops_on_first_frame() {
        let engine = AudioEngine::new(AudioConfig::default());
        let mut c = audio9_chain();
        for _ in 0..10 {
            process_frame(&engine.inner, &mut c, &mut audio9_tone());
        }
        assert!(engine.transmitting());
        engine.set_muted(true);
        let mut f = audio9_tone();
        process_frame(&engine.inner, &mut c, &mut f);
        assert!(!engine.transmitting() && f.iter().all(|&x| x == 0.));
    }
    #[test]
    fn audio9_local_monitor_never_publishes() {
        let engine = AudioEngine::new(AudioConfig::default());
        let mut c = audio9_chain();
        engine.inner.mic_test.store(true, Ordering::Relaxed);
        let mut f = audio9_tone();
        process_frame(&engine.inner, &mut c, &mut f);
        let mut out = [0.; FRAME * 2];
        mix_frame(&engine.inner, &c.config, &mut out);
        assert!(dsp::level_db(&out) > -40. && engine.level_db() > -40.);
        assert!(f.iter().all(|&x| x == 0.) && !engine.transmitting());
        engine.inner.mic_test.store(false, Ordering::Relaxed);
        let mut f = audio9_tone();
        process_frame(&engine.inner, &mut c, &mut f);
        assert!(!engine.transmitting());
        for _ in 0..70 {
            process_frame(&engine.inner, &mut c, &mut audio9_tone());
        }
        assert!(engine.transmitting());
    }
    #[test]
    fn audio9_disconnected_headset_no_surprise_fallback() {
        assert_eq!(choose_device(Some("usb"), None, || Some(42)), None);
        assert_eq!(choose_device(None, None, || Some(42)), Some(42));
        assert_eq!(choose_device(Some("usb"), Some(17), || Some(42)), Some(17));
    }
    #[test]
    fn audio9_manual_trigger_ptt_deafen() {
        let e = AudioEngine::new(AudioConfig::default());
        let mut c = audio9_chain();
        c.config.sensitivity_db = -5.;
        process_frame(&e.inner, &mut c, &mut audio9_tone());
        assert!(!e.transmitting());
        c.config.sensitivity_db = -45.;
        process_frame(&e.inner, &mut c, &mut audio9_tone());
        assert!(e.transmitting());
        c.config.voice_mode = VoiceMode::PushToTalk;
        c.config.ptt_release_ms = 0;
        process_frame(&e.inner, &mut c, &mut audio9_tone());
        assert!(!e.transmitting());
        e.set_push_to_talk(true);
        process_frame(&e.inner, &mut c, &mut audio9_tone());
        assert!(e.transmitting());
        e.set_deafened(true);
        let mut f = audio9_tone();
        process_frame(&e.inner, &mut c, &mut f);
        assert_eq!(f, [0.; FRAME]);
    }
    #[test]
    fn local_streams_are_mixed() {
        let engine = AudioEngine::new(AudioConfig::default());
        let buffer = Arc::new(Mutex::new(VecDeque::new()));
        lock(&engine.inner.remotes).push(Remote::local("player:test", buffer.clone()));
        // Far more than the live backlog limit: local streams keep it all.
        lock(&buffer).extend(std::iter::repeat_n(0.25f32, MAX_REMOTE_BUFFER * 3));
        let config = AudioConfig::default();
        let mut mix = [0.0f32; FRAME * 2];
        mix_frame(&engine.inner, &config, &mut mix);
        let peak = mix.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(peak > 0.1, "peak {peak}");
        assert_eq!(lock(&buffer).len(), MAX_REMOTE_BUFFER * 3 - FRAME * 2);
    }

    /// A remote voice as if fed by a LiveKit track.
    fn live_remote(rt: &tokio::runtime::Runtime, speaker: &str) -> (Remote, Arc<Mutex<VecDeque<f32>>>) {
        let buffer = Arc::new(Mutex::new(VecDeque::new()));
        let mut remote = Remote::local(speaker, buffer.clone());
        remote.task = Some(rt.spawn(std::future::pending::<()>()));
        remote.speaker = Some(speaker.to_owned());
        (remote, buffer)
    }

    #[test]
    fn participant_gain_limits_both_update_paths() {
        let engine = AudioEngine::new(AudioConfig::default());
        let share = crate::screen_volume_key("B");
        for (requested, voice, other) in [
            (3.0, 3.0, 2.0),
            (4.0, 3.0, 2.0),
            (1.4, 1.4, 1.4),
            (-2.0, 0.0, 0.0),
            (f32::NAN, 1.0, 1.0),
            (f32::INFINITY, 1.0, 1.0),
            (f32::NEG_INFINITY, 1.0, 1.0),
        ] {
            for key in ["B", share.as_str(), "player:lab"] {
                engine.set_volume(key, requested);
            }
            let expected = HashMap::from([("B".into(), voice), (share.clone(), other), ("player:lab".into(), other)]);
            assert_eq!(*lock(&engine.inner.volumes), expected, "single {requested}");
            engine.set_volumes(HashMap::from([
                ("B".into(), requested),
                (share.clone(), requested),
                ("player:lab".into(), 0.75),
            ]));
            assert_eq!(*lock(&engine.inner.volumes), expected, "bulk {requested}");
        }
    }

    /// Hardware-free reference for the participant slider range. Use separate
    /// sample positions for B, C, B's screen and the player, then sum a peak.
    #[test]
    fn participant_gain_reference() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let config = AudioConfig::default();
        let engine = AudioEngine::new(config.clone());
        let screen = crate::screen_volume_key("B");
        let mut queues = Vec::new();
        for key in ["B", "C", screen.as_str()] {
            let (mut remote, queue) = live_remote(&rt, key);
            if key == screen {
                remote.speaker = None;
            }
            lock(&engine.inner.remotes).push(remote);
            queues.push(queue);
        }
        let local = Arc::new(Mutex::new(VecDeque::new()));
        lock(&engine.inner.remotes).push(Remote::local("player:lab", local.clone()));
        queues.push(local);
        engine.set_volume("player:lab", 0.25);
        for gain in [0.0, 0.5, 1.0, 1.4, 2.0, 3.0] {
            engine.set_volumes(HashMap::from([("B".into(), gain), ("C".into(), 1.0), (screen.clone(), 0.5)]));
            // Mirror each isolated impulse in both channels with opposite signs.
            for (slot, queue) in queues.iter().enumerate() {
                let mut buf = lock(queue);
                buf.clear();
                buf.resize(PRIME_REMOTE_BUFFER, 0.0);
                buf[slot * 2] = 0.1;
                buf[slot * 2 + 1] = -0.1;
                if slot < 3 {
                    buf[8] = 0.45;
                    buf[9] = -0.45;
                }
            }
            let mut out = [0.0; FRAME * 2];
            mix_frame(&engine.inner, &config, &mut out);
            for (pair, expected) in out.chunks_exact(2).zip([gain * 0.1, 0.1, 0.05, 0.025]) {
                assert!((pair[0] - expected).abs() < 1e-6 && (pair[1] + expected).abs() < 1e-6);
            }
            assert!(out.iter().all(|v| v.is_finite() && v.abs() <= 1.0));
            assert!(out[8] > 0.6 && (out[8] + out[9]).abs() < 1e-6);
            eprintln!(
                "gain={gain:.1} B={:.3} C={:.3} share={:.3} player={:.3} peak={:.6}",
                out[0], out[2], out[4], out[6], out[8]
            );
        }
    }

    /// Compare the actual post-clip output with a linear reference. No device
    /// is opened: these deliberately coincident tones would be very loud.
    #[test]
    fn participant_gain_overload_and_deafen() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let config = AudioConfig::default();
        let engine = AudioEngine::new(config.clone());
        let screen = crate::screen_volume_key("B");
        let mut queues = Vec::new();
        for key in ["B", "C", screen.as_str()] {
            let (mut remote, queue) = live_remote(&rt, key);
            if key == screen {
                remote.speaker = None;
            }
            lock(&engine.inner.remotes).push(remote);
            queues.push(queue);
        }
        let mut mix = [0.0; FRAME * 2];
        for (amplitude, gain, deafened) in [
            (0.1, 3.0, false),
            (0.4, 1.0, false),
            (0.4, 2.0, false),
            (0.4, 3.0, false),
            (0.4, 1.0, true),
            (0.4, 3.0, true),
            (0.1, 3.0, false),
        ] {
            engine.set_deafened(deafened);
            engine.set_volumes(HashMap::from([("B".into(), gain)]));
            let mut reference = [0.0; FRAME];
            // All three sines reach -1 at sample 120, including at unity gain.
            for (slot, (hz, queue)) in [300.0, 700.0, 1100.0].into_iter().zip(&queues).enumerate() {
                let mut buf = lock(queue);
                buf.clear();
                for (i, sum) in reference.iter_mut().enumerate() {
                    let x = amplitude * (std::f32::consts::TAU * hz * i as f32 / RATE as f32).sin();
                    *sum += if slot == 0 { x * gain } else { x };
                    buf.extend([x, x]);
                }
                buf.resize(PRIME_REMOTE_BUFFER, 0.0);
            }
            mix_frame(&engine.inner, &config, &mut mix);
            assert!(mix.iter().all(|v| v.is_finite() && v.abs() <= 1.0));
            if deafened {
                assert!(mix.iter().all(|&v| v == 0.0));
                continue;
            }
            let mut error = 0.0;
            let mut limited = 0;
            for (pair, linear) in mix.chunks_exact(2).zip(reference) {
                assert_eq!(pair[0], pair[1]);
                error += (pair[0] - linear).powi(2);
                if linear.abs() > 0.9 {
                    limited += 1;
                }
            }
            let rms = (error / FRAME as f32).sqrt();
            eprintln!("tone={amplitude} B={gain} above_knee={limited}/{FRAME} rms_delta={rms:.6}");
            if amplitude == 0.1 {
                assert!(rms < 1e-6 && limited == 0);
            } else {
                assert!(rms > 0.0 && limited > 0);
            }
        }
    }

    #[test]
    fn voice_split_bursts_resume_without_a_full_restart() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let config = AudioConfig::default();
        let mut gaps = Vec::new();
        for late in [0, 6, 7, 8] {
            let engine = AudioEngine::new(config.clone());
            let (remote, buffer) = live_remote(&rt, "ann");
            lock(&engine.inner.remotes).push(remote);
            let mut out = [0.0; FRAME * 2];
            let mut sent = 0;
            let mut heard = 0;
            let mut silent = 0;
            for tick in 0..120 {
                // Delay delivery, then release the same PCM in several batches.
                let arrivals = if late == 0 || tick < 30 || tick >= 30 + late + 4 {
                    1
                } else if tick < 30 + late {
                    0
                } else if tick < 30 + late + 3 {
                    2
                } else {
                    late - 2
                };
                for _ in 0..arrivals {
                    sent += 1;
                    let tag = sent as f32 / 512.0;
                    lock(&buffer).extend(std::iter::repeat_n([tag, -tag], FRAME).flatten());
                }
                mix_frame(&engine.inner, &config, &mut out);
                if tick < 5 {
                    assert_eq!(out, [0.0; FRAME * 2]);
                } else if out.iter().all(|&s| s == 0.0) {
                    silent += 1;
                } else {
                    heard += 1;
                    let tag = heard as f32 / 512.0;
                    assert!(out.chunks_exact(2).all(|pair| pair == [tag, -tag]));
                }
            }
            let queued = lock(&buffer).len();
            assert_eq!(sent, 120);
            assert_eq!(queued, (sent - heard) * FRAME * 2);
            let remotes = lock(&engine.inner.remotes);
            eprintln!(
                "late={late} silent={silent} heard={heard} queued={} underruns={} cutbacks={}",
                queued / (FRAME * 2),
                remotes[0].underruns,
                remotes[0].cutbacks
            );
            assert_eq!(remotes[0].cutbacks, 0);
            assert_eq!(remotes[0].underruns, u32::from(late != 0));
            gaps.push(silent);
        }
        assert_eq!(gaps, [0, 1, 2, 3]);
    }

    #[test]
    fn voice_recovery_returns_to_clean_latency() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let config = AudioConfig::default();
        let engine = AudioEngine::new(config.clone());
        let (remote, buffer) = live_remote(&rt, "ann");
        lock(&engine.inner.remotes).push(remote);
        let mut out = [0.0; FRAME * 2];
        let tick = |ms: usize, out: &mut [f32; FRAME * 2]| {
            lock(&buffer).extend(std::iter::repeat_n(0.125, stereo_ms(ms)));
            mix_frame(&engine.inner, &config, out);
        };
        tick(60, &mut out);
        for _ in 0..6 {
            tick(0, &mut out);
        }
        assert_eq!(out, [0.0; FRAME * 2]);
        tick(20, &mut out);
        assert_eq!(out, [0.125; FRAME * 2]);
        tick(60, &mut out);
        assert_eq!(lock(&buffer).len(), stereo_ms(60));
        for _ in 0..600 {
            tick(10, &mut out);
            assert_eq!(out, [0.125; FRAME * 2]);
        }
        assert_eq!(lock(&buffer).len(), stereo_ms(50));
        assert_eq!(lock(&engine.inner.remotes)[0].underruns, 1);
    }

    #[test]
    fn voice_failed_short_restart_rebuilds_full_cushion() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let config = AudioConfig::default();
        let engine = AudioEngine::new(config.clone());
        let (remote, buffer) = live_remote(&rt, "ann");
        lock(&engine.inner.remotes).push(remote);
        let mut out = [0.0; FRAME * 2];
        let mut tick = |ms| {
            lock(&buffer).extend(std::iter::repeat_n(0.125, stereo_ms(ms)));
            mix_frame(&engine.inner, &config, &mut out);
            out[0]
        };
        assert_eq!(tick(60), 0.125);
        for _ in 0..5 {
            assert_eq!(tick(0), 0.125);
        }
        assert_eq!(tick(0), 0.0);
        assert_eq!(tick(20), 0.125);
        assert_eq!(tick(0), 0.125);
        assert_eq!(tick(0), 0.0);
        assert_eq!(tick(20), 0.0);
        assert_eq!(tick(30), 0.0);
        assert_eq!(tick(10), 0.125);
    }

    #[test]
    fn voice_mixer_stall_keeps_latest_pcm() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let config = AudioConfig::default();
        let engine = AudioEngine::new(config.clone());
        let (remote, buffer) = live_remote(&rt, "ann");
        lock(&engine.inner.remotes).push(remote);
        let mut out = [0.0; FRAME * 2];
        // Stop consuming longer than the producer cap. The newest six
        // stereo frames, not the first ones to fill the queue, must survive.
        for tag in 1..=150 {
            let mut input = [tag; FRAME * 2];
            for pair in input.chunks_exact_mut(2) {
                pair[1] = -tag;
            }
            push_remote_pcm(&mut lock(&buffer), &input, true);
        }
        assert!(lock(&buffer).len() <= MAX_REMOTE_BUFFER * 2);
        for tag in 145..=150 {
            mix_frame(&engine.inner, &config, &mut out);
            let expected = tag as f32 / 32768.0;
            assert_eq!(out[..2], [expected, -expected]);
        }
        assert!(lock(&buffer).is_empty());
        assert_eq!(lock(&engine.inner.remotes)[0].cutbacks, 1);
    }

    #[test]
    fn voice_long_gap_expires_incomplete_restart() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let config = AudioConfig::default();
        let engine = AudioEngine::new(config.clone());
        let (remote, buffer) = live_remote(&rt, "ann");
        lock(&engine.inner.remotes).push(remote);
        let mut out = [0.0; FRAME * 2];
        lock(&buffer).resize(stereo_ms(60), 0.125);
        for _ in 0..12 {
            mix_frame(&engine.inner, &config, &mut out);
        }
        lock(&buffer).extend(std::iter::repeat_n(0.125, stereo_ms(20)));
        for _ in 0..30 {
            mix_frame(&engine.inner, &config, &mut out);
            assert_eq!(out, [0.0; FRAME * 2]);
        }
        assert!(engine.speaking().is_empty());
        lock(&buffer).extend(std::iter::repeat_n(0.25, stereo_ms(60)));
        mix_frame(&engine.inner, &config, &mut out);
        assert_eq!(out[0], 0.25);
    }

    #[test]
    fn voice_early_restart_respects_deafen_and_leaves_screen_waiting() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let config = AudioConfig::default();
        let engine = AudioEngine::new(config.clone());
        let (voice, mic) = live_remote(&rt, "ann");
        let (mut share, screen) = live_remote(&rt, &crate::screen_volume_key("ann"));
        share.speaker = None;
        lock(&engine.inner.remotes).extend([voice, share]);
        let mut out = [0.0; FRAME * 2];
        for (buf, voice) in [(&mic, true), (&screen, false)] {
            push_remote_pcm(&mut lock(buf), &[0; PRIME_REMOTE_BUFFER], voice);
        }
        for _ in 0..7 {
            mix_frame(&engine.inner, &config, &mut out);
        }
        assert!(engine.speaking().is_empty());
        engine.set_deafened(true);
        for (buf, voice) in [(&mic, true), (&screen, false)] {
            push_remote_pcm(&mut lock(buf), &[4096; stereo_ms(20)], voice);
        }
        mix_frame(&engine.inner, &config, &mut out);
        assert_eq!(out, [0.0; FRAME * 2]);
        assert_eq!(engine.speaking(), ["ann"]);
        assert_eq!(lock(&mic).len(), stereo_ms(10));
        assert_eq!(lock(&screen).len(), stereo_ms(20));
        engine.set_deafened(false);
        engine.set_volume("ann", 0.0);
        mix_frame(&engine.inner, &config, &mut out);
        assert_eq!(out, [0.0; FRAME * 2]);
        assert!(lock(&mic).is_empty());
        assert_eq!(lock(&screen).len(), stereo_ms(20));
    }

    #[test]
    fn voices_wait_for_a_cushion_and_follow_drift() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let engine = AudioEngine::new(AudioConfig::default());
        let (remote, buffer) = live_remote(&rt, "ann");
        lock(&engine.inner.remotes).push(remote);
        let config = AudioConfig::default();
        let mut mix = [0.0f32; FRAME * 2];
        let loud = |ms: usize| std::iter::repeat_n(0.3f32, stereo_ms(ms));

        // 50 ms isn't enough to start: nothing plays yet.
        lock(&buffer).extend(loud(50));
        mix_frame(&engine.inner, &config, &mut mix);
        assert!(mix.iter().all(|s| *s == 0.0));
        assert_eq!(lock(&buffer).len(), stereo_ms(50));

        // At 60 ms it plays, and Ann shows as speaking right away.
        lock(&buffer).extend(loud(20));
        mix_frame(&engine.inner, &config, &mut mix);
        assert!(mix[0] > 0.1);
        assert_eq!(lock(&buffer).len(), stereo_ms(60));
        assert_eq!(engine.speaking(), ["ann"]);

        // A buffer that grew past 120 ms is drained a little faster.
        lock(&buffer).extend(loud(140));
        mix_frame(&engine.inner, &config, &mut mix);
        assert_eq!(lock(&buffer).len(), stereo_ms(200) - FRAME * 2 - 2);

        // A big backlog (after a stall) is cut back.
        lock(&buffer).extend(loud(300));
        mix_frame(&engine.inner, &config, &mut mix);
        assert_eq!(lock(&buffer).len(), PRIME_REMOTE_BUFFER - FRAME * 2);

        // Silence: speaking ends after the hold time.
        lock(&buffer).clear();
        lock(&buffer).extend(std::iter::repeat_n(0.0f32, stereo_ms(400)));
        for _ in 0..SPEAKING_HOLD_FRAMES {
            mix_frame(&engine.inner, &config, &mut mix);
        }
        assert!(engine.speaking().is_empty());
    }

    #[test]
    fn deafened_voices_still_show_as_speaking() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let engine = AudioEngine::new(AudioConfig::default());
        let (remote, buffer) = live_remote(&rt, "bob");
        lock(&engine.inner.remotes).push(remote);
        engine.inner.deafened.store(true, Ordering::Relaxed);
        lock(&buffer).extend(std::iter::repeat_n(0.3f32, stereo_ms(80)));
        let mut mix = [0.0f32; FRAME * 2];
        mix_frame(&engine.inner, &AudioConfig::default(), &mut mix);
        assert!(mix.iter().all(|s| *s == 0.0), "deafened: nothing heard");
        assert_eq!(engine.speaking(), ["bob"]);
        assert_eq!(lock(&buffer).len(), stereo_ms(70), "and no backlog builds up");
    }
}
