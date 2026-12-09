//! # rusterm
//!
//! A terminal audio spectrum visualizer.
//!
//! `rusterm` captures audio from the default input device (microphone) with
//! [`cpal`], passes the samples from the audio thread to the UI thread through a
//! lock-free single-producer / single-consumer ring buffer ([`ringbuf`]), runs an
//! FFT on the newest [`WINDOW_SIZE`] samples ([`rustfft`]), and draws a
//! log-spaced bar chart of the spectrum with [`ratatui`] at about 60 fps.
//!
//! ## Data flow
//!
//! ```text
//! mic ──cpal callback──► write_samples ──► HeapRb<f32> ──► drain_audio
//!                         (to mono f32)     (~1 s)            │
//!                                                             ▼
//!                  view ◄── spectrum_bars ◄── compute_spectrum (Hann + FFT + dB)
//! ```
//!
//! The UI loosely follows The Elm Architecture (TEA) as described in the ratatui
//! docs: a [`Model`] holds all state, [`Message`]s describe what happened,
//! [`update`] changes the model, and [`view`] draws it.
//!
//! ## Controls
//!
//! | Key                  | Action |
//! |----------------------|--------|
//! | `q`, `Esc`, `Ctrl+C` | Quit   |

use std::f32::consts::PI;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample};
use ratatui::{
    DefaultTerminal, Frame,
    crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    layout::{Alignment, Constraint, Layout},
    style::{Color, Style},
    widgets::{Bar, BarChart, BarGroup, Block, Gauge, Paragraph},
};

use ringbuf::{
    HeapCons, HeapProd, HeapRb,
    traits::{Consumer, Producer, Split},
};

use rustfft::{Fft, FftPlanner, num_complex::Complex}; // algorithm to split raw 48khz data into 1024 samples, samples then go into bars

/// Target time between redraws, ~60fps
const FRAME_TIME: Duration = Duration::from_micros(16_667);

/// Number of samples fed to each FFT.
///
/// Powers of two are fastest for the FFT. At 48 kHz, 2048 samples is about
/// 43 ms of audio and gives a frequency resolution of
/// `48_000 / 2048 ≈ 23.4 Hz` per bin.
const WINDOW_SIZE: usize = 2048;

/// Lowest frequency (Hz) shown by the bar chart.
const MIN_HZ: f32 = 40.0;
/// Highest frequency (Hz) shown by the bar chart. Clamped to Nyquist
/// (`sample_rate / 2`) at runtime.
const MAX_HZ: f32 = 16_000.0;
/// Level (dBFS) that maps to an empty bar. Anything quieter is drawn as zero.
const DB_FLOOR: f32 = -80.0;
/// Width of each bar in terminal columns.
const BAR_WIDTH: u16 = 2;
/// Gap between bars in terminal columns.
const BAR_GAP: u16 = 1;

/// Entry point: opens the default microphone, starts capture, and runs the TUI.
///
/// Steps:
/// 1. Pick the default `cpal` host and its default input device.
/// 2. Read the device's default input config (sample rate, channels, sample format)
///    and print it.
/// 3. Create a ring buffer holding about one second of mono `f32` samples and split
///    it into a producer (audio thread) and a consumer (UI thread).
/// 4. Build an input stream for the device's native sample format with
///    [`build_stream`] and start it.
/// 5. Put the terminal into raw / alternate-screen mode, run the UI loop ([`run`]),
///    and always restore the terminal afterwards, even if the loop failed.
///
/// Capture stops when `stream` is dropped at the end of this function.
///
/// # Errors
///
/// Returns an error if:
/// - no default input device is available (`"no input device available"`);
/// - the device's default input config can't be queried
///   ([`cpal::DefaultStreamConfigError`]);
/// - the device name can't be read ([`cpal::DeviceNameError`]);
/// - the device uses a sample format this program doesn't handle
///   (`"unsupported sample format: ..."`);
/// - the input stream can't be built ([`cpal::BuildStreamError`]) or started
///   ([`cpal::PlayStreamError`]);
/// - drawing to or reading from the terminal fails in [`run`] ([`std::io::Error`]).
fn main() -> Result<()> {
    let host = cpal::default_host(); // Use default host settings
    let device = host
        .default_input_device()
        .ok_or_else(|| anyhow!("no input device available"))?; // connect to default mic device
    let supported = device.default_input_config()?; // default mic config

    println!("Device: {}", device.name()?);
    println!(
        "Config: {} Hz, {} channel(s), {}",
        supported.sample_rate().0,
        supported.channels(),
        supported.sample_format()
    );

    let format = supported.sample_format();
    let config: cpal::StreamConfig = supported.into();
    let sample_rate = config.sample_rate.0 as f32;

    // Ring buffer of normalized mono f32 samples. Capacity is ~1 second of audio,
    // single producer, single consumer ringbuff. Use to pass data from the audio callback to the ratatui thread for display.
    let rb = HeapRb::<f32>::new(config.sample_rate.0 as usize); // we allocate once and share with all resources
    let (producer, consumer) = rb.split();

    // Data format is based on device, I believe its f32 on windows
    let stream = match format {
        SampleFormat::I8 => build_stream::<i8>(&device, &config, producer)?,
        SampleFormat::I16 => build_stream::<i16>(&device, &config, producer)?,
        SampleFormat::I32 => build_stream::<i32>(&device, &config, producer)?,
        SampleFormat::U8 => build_stream::<u8>(&device, &config, producer)?,
        SampleFormat::U16 => build_stream::<u16>(&device, &config, producer)?,
        SampleFormat::F32 => build_stream::<f32>(&device, &config, producer)?,
        SampleFormat::F64 => build_stream::<f64>(&device, &config, producer)?,
        other => bail!("unsupported sample format: {other}"),
    };

    stream.play()?;

    let mut terminal = ratatui::init(); // init ratatui terminal
    let result = run(&mut terminal, consumer, sample_rate); // draw the UI and handle input events, pass consumer to app
    ratatui::restore(); // restore terminal to normal state, avoid terminal from getting stuck in raw mode
    result
}

/// Builds an input stream that converts captured audio to mono `f32` and pushes
/// it into the ring buffer.
///
/// The stream is created paused on some backends; call
/// [`StreamTrait::play`](cpal::traits::StreamTrait::play) on the result to start
/// capture. The data callback runs on the audio thread and hands each block to
/// [`write_samples`]. Stream errors (for example, the device being unplugged) are
/// printed to stderr and do not stop the program.
///
/// # Type parameters
///
/// - `T`: the device's native sample type (`i8`, `i16`, `i32`, `u8`, `u16`,
///   `f32` or `f64`). It must be convertible to `f32` through
///   [`FromSample`].
///
/// # Arguments
///
/// - `device`: the input device to capture from.
/// - `config`: the stream configuration (sample rate, channel count, buffer size).
///   `config.channels` is used to downmix interleaved frames to mono.
/// - `producer`: the write end of the ring buffer. It is moved into the audio
///   callback, which becomes its only owner.
///
/// # Returns
///
/// The [`cpal::Stream`] handle. Capture continues for as long as this handle is
/// alive; dropping it stops the stream.
///
/// # Errors
///
/// Returns [`cpal::BuildStreamError`] (wrapped in [`anyhow::Error`]) if the
/// device rejects the configuration or the sample type, or is no longer available.
///
/// # Examples
///
/// ```ignore
/// let rb = HeapRb::<f32>::new(48_000);
/// let (producer, consumer) = rb.split();
/// let stream = build_stream::<f32>(&device, &config, producer)?;
/// stream.play()?;
/// ```
fn build_stream<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    mut producer: HeapProd<f32>,
) -> Result<cpal::Stream>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let channels = config.channels as usize;
    let stream = device.build_input_stream(
        config,
        move |data: &[T], _: &cpal::InputCallbackInfo| write_samples(data, channels, &mut producer),
        |err| eprintln!("stream error: {err}"),
        None, // no timeout
    )?;
    Ok(stream)
}

/// Converts one block of interleaved samples to mono `f32` and pushes it into
/// the ring buffer.
///
/// Each frame (one sample per channel) is converted to `f32` in `-1.0..=1.0`,
/// the channels are averaged into a single mono sample, and the result is clamped
/// to `-1.0..=1.0`. Runs on the real-time audio thread, so it never blocks or
/// allocates.
///
/// If the ring buffer fills up (the UI thread isn't draining it fast enough), the
/// rest of the block is dropped rather than waiting. Any trailing partial frame
/// (when `data.len()` isn't a multiple of `channels`) is ignored.
///
/// # Type parameters
///
/// - `T`: the device's native sample type; must be convertible to `f32`.
///
/// # Arguments
///
/// - `data`: interleaved samples from the device, e.g. `[L, R, L, R, ...]` for stereo.
/// - `channels`: number of channels per frame.
/// - `producer`: write end of the ring buffer.
///
/// # Panics
///
/// Panics if `channels` is `0`, because
/// [`chunks_exact`](slice::chunks_exact) panics on a chunk size of zero.
///
/// # Examples
///
/// ```ignore
/// let rb = HeapRb::<f32>::new(16);
/// let (mut prod, mut cons) = rb.split();
///
/// // Two stereo frames of i16 samples: (max, 0) and (min, min).
/// write_samples(&[i16::MAX, 0, i16::MIN, i16::MIN], 2, &mut prod);
///
/// let out: Vec<f32> = cons.pop_iter().collect();
/// assert_eq!(out.len(), 2);
/// assert!((out[0] - 0.5).abs() < 1e-3); // (1.0 + 0.0) / 2
/// assert_eq!(out[1], -1.0);             // (-1.0 + -1.0) / 2
/// ```
fn write_samples<T>(data: &[T], channels: usize, producer: &mut HeapProd<f32>)
where
    T: Sample,
    f32: FromSample<T>,
{
    for frame in data.chunks_exact(channels) {
        let sum: f32 = frame.iter().map(|&s| f32::from_sample(s)).sum();
        let mono = (sum / channels as f32).clamp(-1.0, 1.0);
        if producer.try_push(mono).is_err() {
            // Buffer full: the UI isn't keeping up. Drop the rest of this block.
            break;
        }
    }
}

// Trying to follow ELM as explained in ratatui docs

/// Application state, following The Elm Architecture (TEA) as described in the
/// ratatui docs.
///
/// Holds the read end of the ring buffer, the rolling window of recent samples,
/// and all FFT resources. Everything the FFT needs is allocated once in
/// [`new_model`] and reused every frame, so the UI loop doesn't allocate in
/// steady state.
struct Model {
    /// `false` once a [`Message::Quit`] has been handled; ends the [`run`] loop.
    running: bool,
    /// Read end of the ring buffer (the single consumer).
    consumer: HeapCons<f32>, // use to read data from the buf, our single consumer
    /// The newest samples, at most [`WINDOW_SIZE`] once trimmed by [`drain_audio`].
    samples: Vec<f32>, // where we keep our samples for visualization
    /// Device sample rate in Hz (commonly 48 000 on Windows).
    sample_rate: f32, // device sample rate, I think its 48 khz on windows

    /// Planned forward FFT of length [`WINDOW_SIZE`].
    fft: Arc<dyn Fft<f32>>, // transform
    /// Periodic Hann window coefficients; taper both ends of a chunk to zero to
    /// reduce spectral leakage.
    window: Vec<f32>, // Hann coeffs, used to flatten ends of a fft
    /// `2 / sum(window)`. Turns raw FFT magnitudes into amplitudes, so a
    /// full-scale sine reads about 0 dBFS.
    window_scale: f32, // 2 / sum(window), normalizes magnitude to amplitude, makes results more readable
    /// FFT input/output buffer: windowed samples go in, the complex spectrum comes out.
    fft_buf: Vec<Complex<f32>>, // samples go in, result is the spectrum
    /// Scratch memory the FFT needs to do its work in place.
    scratch: Vec<Complex<f32>>, // extra memory fft needs to fo work

    /// Magnitude in dBFS for each bin from 0 to Nyquist (`WINDOW_SIZE / 2` bins).
    /// This is what [`view`] draws.
    spectrum: Vec<f32>, // what is passed to the view, final results
}

/// Creates the initial [`Model`] and prepares the FFT resources.
///
/// Plans a forward FFT of length [`WINDOW_SIZE`], computes the periodic Hann
/// window and its amplitude normalization factor, and allocates the FFT, scratch,
/// sample and spectrum buffers. The spectrum starts at -120 dB (silence) until
/// enough samples have arrived for the first FFT.
///
/// # Arguments
///
/// - `consumer`: read end of the ring buffer that the audio callback writes to.
/// - `sample_rate`: device sample rate in Hz, used to map FFT bins to frequencies.
///
/// # Returns
///
/// A `Model` with `running == true`, ready for [`run`].
///
/// # Examples
///
/// ```ignore
/// let (_producer, consumer) = HeapRb::<f32>::new(48_000).split();
/// let model = new_model(consumer, 48_000.0);
/// assert!(model.running);
/// assert_eq!(model.spectrum.len(), WINDOW_SIZE / 2);
/// // Sum of a periodic Hann window of length N is N / 2.
/// assert!((model.window_scale - 2.0 / (WINDOW_SIZE as f32 / 2.0)).abs() < 1e-6);
/// ```
fn new_model(consumer: HeapCons<f32>, sample_rate: f32) -> Model {
    let fft = FftPlanner::<f32>::new().plan_fft_forward(WINDOW_SIZE);
    let scratch_len = fft.get_inplace_scratch_len();

    // Periodic Hann window: tapers both ends of the chunk to zero
    let window: Vec<f32> = (0..WINDOW_SIZE)
        .map(|n| 0.5 - 0.5 * (2.0 * PI * n as f32 / WINDOW_SIZE as f32).cos())
        .collect();
    let window_scale = 2.0 / window.iter().sum::<f32>();

    Model {
        running: true,
        consumer,
        samples: Vec::with_capacity(WINDOW_SIZE * 2),
        sample_rate,
        fft,
        window,
        window_scale,
        fft_buf: vec![Complex::new(0.0, 0.0); WINDOW_SIZE],
        scratch: vec![Complex::new(0.0, 0.0); scratch_len],
        spectrum: vec![-120.0; WINDOW_SIZE / 2],
    }
}

/// Events that can change the [`Model`], handled by [`update`].
///
/// Ideal expansion avenues: pause, raise gain, lower gain.
enum Message {
    /// A new frame is due: pull audio from the ring buffer and recompute the spectrum.
    Tick,
    /// The user asked to quit.
    Quit,
}

/// Runs the main UI loop until the user quits.
///
/// Each iteration:
/// 1. Sends [`Message::Tick`] to [`update`] to pull new audio and recompute the
///    spectrum.
/// 2. Redraws the screen with [`view`].
/// 3. Waits for keyboard input until the next frame deadline ([`FRAME_TIME`]
///    after the previous one), handling every key event that arrives in the
///    meantime. If drawing fell behind, the deadline jumps to "now" instead of
///    trying to catch up with a burst of frames.
///
/// # Arguments
///
/// - `terminal`: a ratatui terminal already initialized with [`ratatui::init`].
/// - `consumer`: read end of the audio ring buffer.
/// - `sample_rate`: device sample rate in Hz.
///
/// # Returns
///
/// `Ok(())` when the loop ends because of a [`Message::Quit`].
///
/// # Errors
///
/// Returns [`std::io::Error`] (wrapped in [`anyhow::Error`]) if drawing to the
/// terminal fails, or if polling or reading terminal events fails.
fn run(terminal: &mut DefaultTerminal, consumer: HeapCons<f32>, sample_rate: f32) -> Result<()> {
    let mut model = new_model(consumer, sample_rate);
    let mut next_frame = Instant::now();

    while model.running {
        update(&mut model, Message::Tick);
        terminal.draw(|frame| view(&model, frame))?;

        next_frame += FRAME_TIME;
        let now = Instant::now();
        if next_frame < now {
            next_frame = now; // if draw fall behind skip to current 
        }

        while model.running {
            let Some(remaining) = next_frame.checked_duration_since(Instant::now()) else {
                break;
            };
            if !event::poll(remaining)? {
                break; // deadline reached, no more input
            }
            if let Some(msg) = handle_event(event::read()?) {
                update(&mut model, msg);
            }
        }
    }
    Ok(())
}

/// Translates a terminal event into a [`Message`].
///
/// Only key *presses* are considered; key releases and repeats (reported on
/// some platforms such as Windows), mouse, resize and other events are ignored.
/// This function doesn't wait: [`run`] polls for events and calls it once per
/// event.
///
/// # Arguments
///
/// - `event`: an event returned by [`crossterm::event::read`](event::read).
///
/// # Returns
///
/// - `Some(Message::Quit)` for `q`, `Esc` or `Ctrl+C`.
/// - `None` for anything else.
///
/// # Examples
///
/// ```ignore
/// use ratatui::crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
///
/// let q = Event::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE));
/// assert!(matches!(handle_event(q), Some(Message::Quit)));
///
/// let ctrl_c = Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
/// assert!(matches!(handle_event(ctrl_c), Some(Message::Quit)));
///
/// let x = Event::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
/// assert!(handle_event(x).is_none());
/// ```
fn handle_event(event: Event) -> Option<Message> {
    let Event::Key(key) = event else {
        return None;
    };

    if key.kind != KeyEventKind::Press {
        // react to key press
        return None;
    }

    let ctrl_c = key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c');
    if ctrl_c || matches!(key.code, KeyCode::Char('q') | KeyCode::Esc) {
        // if ctrl+c or q or esc pressed, send quit message
        Some(Message::Quit)
    } else {
        None
    }
}

/// Updates the model in response to a [`Message`].
///
/// - [`Message::Tick`]: pulls new audio from the ring buffer ([`drain_audio`]),
///   then recomputes the spectrum ([`compute_spectrum`]).
/// - [`Message::Quit`]: sets `model.running` to `false`, which ends [`run`].
///
/// # Arguments
///
/// - `model`: the application state to change.
/// - `msg`: what happened.
///
/// # Examples
///
/// ```ignore
/// let (_p, c) = HeapRb::<f32>::new(1024).split();
/// let mut model = new_model(c, 48_000.0);
/// update(&mut model, Message::Quit);
/// assert!(!model.running);
/// ```
fn update(model: &mut Model, msg: Message) {
    match msg {
        Message::Tick => {
            // Every tick we do these actions
            drain_audio(model); // pull raw data in ringbuf into model
            compute_spectrum(model) // window -> Hann -> fft -> results in decibel information for blocks
        }
        Message::Quit => model.running = false,
    }
}

/// Moves everything currently in the ring buffer into `model.samples`, then
/// trims it so only the newest [`WINDOW_SIZE`] samples remain.
///
/// Older samples are discarded from the front, so `model.samples` always holds
/// the most recent audio in chronological order. Until enough audio has
/// arrived, it may hold fewer than `WINDOW_SIZE` samples.
///
/// # Arguments
///
/// - `model`: the application state; its `consumer` is drained and its
///   `samples` are extended and trimmed.
///
/// # Examples
///
/// ```ignore
/// let (mut p, c) = HeapRb::<f32>::new(WINDOW_SIZE * 2).split();
/// let mut model = new_model(c, 48_000.0);
///
/// p.push_slice(&vec![0.5; WINDOW_SIZE + 100]);
/// drain_audio(&mut model);
/// assert_eq!(model.samples.len(), WINDOW_SIZE); // oldest 100 dropped
/// ```
fn drain_audio(model: &mut Model) {
    model.samples.extend(model.consumer.pop_iter());
    if model.samples.len() > WINDOW_SIZE {
        let excess = model.samples.len() - WINDOW_SIZE;
        model.samples.drain(..excess);
    }
}

/// Runs the FFT on the current sample window and stores the magnitude of each
/// bin, in dBFS, in `model.spectrum`.
///
/// Steps:
/// 1. Multiply each sample by the Hann window and copy it into `fft_buf` as a
///    complex number with zero imaginary part.
/// 2. Run the forward FFT in place.
/// 3. For the first `WINDOW_SIZE / 2` bins (the second half mirrors the first
///    for real input), compute `20 * log10(|X| * window_scale)`. A tiny offset
///    (`1e-10`) avoids `log10(0)`, so silence reads about -200 dB instead of
///    negative infinity.
///
/// Bin `k` covers frequency `k * sample_rate / WINDOW_SIZE` Hz.
///
/// If fewer than [`WINDOW_SIZE`] samples have arrived, this returns without
/// changing `model.spectrum`.
///
/// # Arguments
///
/// - `model`: the application state; reads `samples`, `window` and
///   `window_scale`, and writes `fft_buf`, `scratch` and `spectrum`.
///
/// # Panics
///
/// Panics inside `rustfft` if `fft_buf` isn't [`WINDOW_SIZE`] long or `scratch`
/// is shorter than the FFT's required scratch length. [`new_model`] sets both
/// correctly, so this can only happen if those buffers are resized elsewhere.
///
/// # Examples
///
/// ```ignore
/// let (_p, c) = HeapRb::<f32>::new(1).split();
/// let mut model = new_model(c, 48_000.0);
///
/// // Full-scale sine exactly on bin 64 (64 * 48_000 / 2048 = 1500 Hz).
/// model.samples = (0..WINDOW_SIZE)
///     .map(|n| (2.0 * PI * 64.0 * n as f32 / WINDOW_SIZE as f32).sin())
///     .collect();
/// compute_spectrum(&mut model);
/// assert!(model.spectrum[64].abs() < 0.1); // about 0 dBFS
/// ```
fn compute_spectrum(model: &mut Model) {
    if model.samples.len() < WINDOW_SIZE {
        return; // FFT requires enough samples for the entire window, return and wait for it to fill
    }

    // Apply the Hann window while copying into the complex buffer
    for ((dst, &s), &w) in model
        .fft_buf
        .iter_mut()
        .zip(&model.samples)
        .zip(&model.window)
    {
        *dst = Complex::new(s * w, 0.0);
    }

    // FFT in place
    model
        .fft
        .process_with_scratch(&mut model.fft_buf, &mut model.scratch);

    // First half is the non mirrored section, convert to dB measurements
    let scale = model.window_scale;
    for (out, c) in model
        .spectrum
        .iter_mut()
        .zip(&model.fft_buf[..WINDOW_SIZE / 2])
    {
        let mag = c.norm() * scale;
        *out = 20.0 * (mag + 1e-10).log10();
    }
}

/// Draws one frame of the UI from the current model.
///
/// Layout, top to bottom:
/// - **Header** (3 rows): the title `rusterm`.
/// - **Level** (3 rows): a gauge showing the peak absolute sample value in the
///   current window, labeled with peak and RMS. Useful for checking that audio
///   is flowing through the ring buffer.
/// - **Body** (remaining rows): a bar chart of the spectrum from [`MIN_HZ`] to
///   [`MAX_HZ`], with as many bars as fit in the width. The title shows the
///   loudest bin's frequency and level (bin 0, the DC offset, is skipped).
/// - **Footer** (1 row): key help.
///
/// Rendering only reads from `model`; all computation that changes state happens
/// in [`update`].
///
/// # Arguments
///
/// - `model`: the application state to draw.
/// - `frame`: the ratatui frame to render into, provided by
///   [`Terminal::draw`](ratatui::Terminal::draw).// Actual rendering of the UI. For now it just draws a header, footer, and placeholder for the visualizer.
// Pulls info from our model to display the visualizer and other info in the future.
fn view(model: &Model, frame: &mut Frame) {
    let [header, level, body, footer] = Layout::vertical([
        // add gauges_area if testing that again, with length(3*n)
        // our actual terminal layout pieces
        Constraint::Length(3),
        Constraint::Length(3),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .areas(frame.area());

    frame.render_widget(
        Paragraph::new("rusterm")
            .alignment(Alignment::Center)
            .block(Block::bordered()),
        header,
    );

    // Simple level meter so we can see data flowing through the ring buffer.
    let peak = model.samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    let rms = if model.samples.is_empty() {
        0.0
    } else {
        (model.samples.iter().map(|s| s * s).sum::<f32>() / model.samples.len() as f32).sqrt()
    };

    frame.render_widget(
        Gauge::default()
            .block(Block::bordered().title(" Level "))
            .gauge_style(Style::new().fg(Color::Green))
            .ratio(peak as f64)
            .label(format!("peak {peak:.3}  rms {rms:.3}")),
        level,
    );

    let (loudest_bin, loudest_db) =
        model
            .spectrum
            .iter()
            .enumerate()
            .skip(1)
            .fold((0, f32::NEG_INFINITY), |best, (i, &db)| {
                if db > best.1 { (i, db) } else { best }
            });
    let loudest_hz = loudest_bin as f32 * model.sample_rate / WINDOW_SIZE as f32;

    let inner_width = body.width.saturating_sub(2);
    let bar_count = (inner_width / (BAR_WIDTH + BAR_GAP)) as usize;
    let heights = spectrum_bars(&model.spectrum, model.sample_rate, bar_count);

    let bars: Vec<Bar> = heights
        .iter()
        .map(|&h| Bar::default().value(h).text_value(String::new()))
        .collect();

    frame.render_widget(
        BarChart::default()
            .block(Block::bordered().title(format!(
                " Visualizer  ({MIN_HZ:.0} Hz - {MAX_HZ:.0} Hz)  loudest: {loudest_hz:.0} Hz at {loudest_db:.1} dB "
            )))
            .data(BarGroup::default().bars(&bars))
            .bar_width(BAR_WIDTH)
            .bar_gap(BAR_GAP)
            .bar_style(Style::new().fg(Color::Green))
            .max(100),
        body,
    );

    frame.render_widget(
        Paragraph::new("q / Esc: quit").style(Style::new().fg(Color::DarkGray)),
        footer,
    );
}

/// Groups the FFT spectrum into `count` log-spaced bars and scales each to `0..=100`.
///
/// The range [`MIN_HZ`] to `min(MAX_HZ, sample_rate / 2)` is split into `count`
/// bands whose edges are evenly spaced on a logarithmic scale, so each bar covers
/// the same musical interval. Low frequencies get more bars and each covers few
/// bins; high frequencies are condensed into fewer bars covering many bins. Each
/// band always includes at least one bin, even when it's narrower than a bin at
/// the low end.
///
/// Each bar takes the **maximum** dB value in its band, then maps
/// [`DB_FLOOR`]`..=0` dBFS linearly onto `0..=100` (values outside are clamped).
///
/// # Arguments
///
/// - `spectrum`: magnitudes in dBFS for bins `0..WINDOW_SIZE / 2`, as produced by
///   [`compute_spectrum`]. Bin `k` is at `k * sample_rate / WINDOW_SIZE` Hz.
/// - `sample_rate`: device sample rate in Hz.
/// - `count`: number of bars to produce, usually as many as fit in the terminal width.
///
/// # Returns
///
/// A vector of `count` bar heights in `0..=100`, ordered from lowest to highest
/// frequency. Returns an empty vector if `count` is `0` or `spectrum` is empty.
///
/// # Examples
///
/// ```ignore
/// // Silence at the floor -> all bars empty.
/// let quiet = vec![DB_FLOOR; WINDOW_SIZE / 2];
/// assert_eq!(spectrum_bars(&quiet, 48_000.0, 4), vec![0, 0, 0, 0]);
///
/// // Everything at 0 dBFS -> all bars full.
/// let loud = vec![0.0; WINDOW_SIZE / 2];
/// assert_eq!(spectrum_bars(&loud, 48_000.0, 4), vec![100, 100, 100, 100]);
///
/// // Halfway between the floor and 0 dBFS -> half height.
/// let mid = vec![DB_FLOOR / 2.0; WINDOW_SIZE / 2];
/// assert_eq!(spectrum_bars(&mid, 48_000.0, 3), vec![50, 50, 50]);
///
/// // No room for bars.
/// assert!(spectrum_bars(&loud, 48_000.0, 0).is_empty());
/// ```
fn spectrum_bars(spectrum: &[f32], sample_rate: f32, count: usize) -> Vec<u64> {
    if count == 0 || spectrum.is_empty() {
        return Vec::new();
    }

    let hz_per_bin = sample_rate / WINDOW_SIZE as f32;
    let max_hz = MAX_HZ.min(sample_rate / 2.0); // can't go past Nyquist, above this point humans don't even hear it
    let ratio = max_hz / MIN_HZ;

    (0..count)
        .map(|i| {
            let lo_hz = MIN_HZ * ratio.powf(i as f32 / count as f32);
            let hi_hz = MIN_HZ * ratio.powf((i + 1) as f32 / count as f32);

            // At the low end a band can be narrower than one bin, so always take at least one.q
            let lo = ((lo_hz / hz_per_bin) as usize).min(spectrum.len() - 1);
            let hi = ((hi_hz / hz_per_bin).ceil() as usize).clamp(lo + 1, spectrum.len());

            let db = spectrum[lo..hi]
                .iter()
                .copied()
                .fold(f32::NEG_INFINITY, f32::max);

            let norm = ((db - DB_FLOOR) / -DB_FLOOR).clamp(0.0, 1.0);
            (norm * 100.0) as u64
        })
        .collect()
}
