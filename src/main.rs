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

use rustfft::{Fft, FftPlanner, num_complex::Complex}; // algorithm to split raw data into n bars

const FRAME_TIME: Duration = Duration::from_micros(16_667); // 1/60 of a sec, 60 fps

// ui uses this much info to draw, fft prefers powers of 2
const WINDOW_SIZE: usize = 2048;

// bar chart constants
const MIN_HZ: f32 = 40.0;
const MAX_HZ: f32 = 16_000.0;
const DB_FLOOR: f32 = -80.0;
const BAR_WIDTH: u16 = 2;
const BAR_GAP: u16 = 1;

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

    //println!("Listening... press Enter to quit.");
    //std::io::stdin().read_line(&mut String::new())?;
    //Ok(()) // dropping the stream stops capture

    let mut terminal = ratatui::init(); // init ratatui terminal
    let result = run(&mut terminal, consumer, sample_rate); // draw the UI and handle input events, pass consumer to app
    ratatui::restore(); // restore terminal to normal state, avoid terminal from getting stuck in raw mode
    result
}

// Build a stream for the given device and configuration, with the given sample type.
// For now print the data but eventually send to a ringbuf that a ratatui thread can read from and display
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

// Take any input format and make it into f32
// clamp it to -1 to 1. Average left and right channels to mono
// then write to the buf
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

// Our application state and data.
// Eventually it should contain the data pulled from the mic to display stuff
struct Model {
    running: bool,
    consumer: HeapCons<f32>, // use to read data from the buf, our single consumer
    samples: Vec<f32>,       // where we keep our samples for visualization
    sample_rate: f32,        // device sample rate, I think its 48 khz on windows

    // FFT, mostly allocated once and calculated once before reuse
    fft: Arc<dyn Fft<f32>>,     // transform
    window: Vec<f32>,           // Hann coeffs, used to flatten ends of a fft
    window_scale: f32, // 2 / sum(window), normalizes magnitude to amplitude, makes results more readable
    fft_buf: Vec<Complex<f32>>, // samples go in, result is the spectrum
    scratch: Vec<Complex<f32>>, // extra memory fft needs to fo work

    spectrum: Vec<f32>, // what is passed to the view, final results
}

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

// Used to track user input events. For now we only have a quit event.
// Ideally we will later have
// change event, pause, raise gain. lower gain
enum Message {
    Tick, // pull audio from buff every tick
    Quit,
}

// Update the model based on the message received.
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

// Translate terminal input into a Message. Waits at most one frame, so the
// loop keeps redrawing even with no input.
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

// Based off the message received update app state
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

// Move everything currently in the ring buffer into the sample window,
// then trim it so only the newest WINDOW_SIZE samples remain.
fn drain_audio(model: &mut Model) {
    model.samples.extend(model.consumer.pop_iter());
    if model.samples.len() > WINDOW_SIZE {
        let excess = model.samples.len() - WINDOW_SIZE;
        model.samples.drain(..excess);
    }
}

// Run the FFT on the current window and store magnitudes (dB) in model.spectrum.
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

// Actual rendering of the UI. For now it just draws a header, footer, and placeholder for the visualizer.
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

    // At 48khz, with a fft window of 2048, useful data sits in the first 400ish bins
    // since human hearing is really limited to about 0-20k hz.
    // with each bin standing for about a 45hz increment, bin 444 is our max
    /*
    let bins = [4, 20, 80, 300];
    let gauge_areas = Layout::vertical([Constraint::Length(3); 4]).split(gauges_area);

    for (&bin, &area) in bins.iter().zip(gauge_areas.iter()) {
        let db = model.spectrum.get(bin).copied().unwrap_or(-120.0);
        let ratio = ((db + 120.0) / 120.0).clamp(0.0, 1.0) as f64;

        frame.render_widget(
            Gauge::default()
                .block(Block::bordered().title(format!(" Bin {bin} ")))
                .gauge_style(Style::new().fg(Color::Green))
                .ratio(ratio)
                .label(format!("{db:.1} dB")),
            area,
        );
    }
        */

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

    /*
    // Placeholder: the visualizer (bar chart / waveform) will be rendered here.
    frame.render_widget(
        Paragraph::new(format!(
            "visualizer goes here\n{} samples buffered\nloudest: {:.0} Hz at {:.1} db",
            model.samples.len(),
            loudest_hz,
            loudest_db,
        ))
        .alignment(Alignment::Center)
        .block(Block::bordered().title(" Visualizer ")),
        body,
    );
    */

    frame.render_widget(
        Paragraph::new("q / Esc: quit").style(Style::new().fg(Color::DarkGray)),
        footer,
    );
}

// take the entire spectrum and split into bars for the visualizer
// each bar gets the max found in a bin in its range
// ranges are not even, highe rfrequencies are condensed were as lower ones
// get more pars per range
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
