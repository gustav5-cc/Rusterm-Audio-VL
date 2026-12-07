use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample};
use ratatui::{
    DefaultTerminal, Frame,
    crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    layout::{Alignment, Constraint, Layout},
    style::{Color, Style},
    widgets::{Block, Paragraph},
};

const FRAME_TIME: Duration = Duration::from_millis(33);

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

    // Data format is based on device, I believe its f32 on windows
    let stream = match format {
        SampleFormat::I8 => build_stream::<i8>(&device, &config)?,
        SampleFormat::I16 => build_stream::<i16>(&device, &config)?,
        SampleFormat::I32 => build_stream::<i32>(&device, &config)?,
        SampleFormat::U8 => build_stream::<u8>(&device, &config)?,
        SampleFormat::U16 => build_stream::<u16>(&device, &config)?,
        SampleFormat::F32 => build_stream::<f32>(&device, &config)?,
        SampleFormat::F64 => build_stream::<f64>(&device, &config)?,
        other => bail!("unsupported sample format: {other}"),
    };

    stream.play()?;

    //println!("Listening... press Enter to quit.");
    //std::io::stdin().read_line(&mut String::new())?;
    //Ok(()) // dropping the stream stops capture

    let mut terminal = ratatui::init(); // init ratatui terminal
    let result = run(&mut terminal); // draw the UI and handle input events
    ratatui::restore(); // restore terminal to normal state, avoid terminal from getting stuck in raw mode
    result
}

// Build a stream for the given device and configuration, with the given sample type.
// For now print the data but eventually send to a ringbuf that a ratatui thread can read from and display
fn build_stream<T>(device: &cpal::Device, config: &cpal::StreamConfig) -> Result<cpal::Stream>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let stream = device.build_input_stream(
        config,
        |data: &[T], _: &cpal::InputCallbackInfo| print_data(data),
        |err| eprintln!("stream error: {err}"),
        None, // no timeout
    )?;
    Ok(stream)
}

// I believe on windows input is already f32 but on other devices it may not be
// For the bar chart info we'll need to run it through a FFT and the rust crate
// for fft mentions using f32 data ideally
fn print_data<T>(data: &[T])
where
    T: Sample,
    f32: FromSample<T>,
{
    // Samples are interleaved by channel. Convert to f32 in -1.0..1.0.
    let peak = data
        .iter()
        .map(|&s| f32::from_sample(s).abs())
        .fold(0.0, f32::max);
    let first: Vec<f32> = data.iter().take(8).map(|&s| f32::from_sample(s)).collect();

    //println!("len={:5} peak={peak:.4} first={first:+.4?}", data.len());
}

// Trying to follow ELM as explained in ratatui docs

// Our application state and data.
// Eventually it should contain the data pulled from the mic to display stuff
struct Model {
    running: bool,
}

// Used to track user input events. For now we only have a quit event.
// Ideally we will later have
// change event, pause, raise gain. lower gain
enum Message {
    Quit,
}

// Update the model based on the message received.
fn run(terminal: &mut DefaultTerminal) -> Result<()> {
    let mut model = Model { running: true };

    while model.running {
        terminal.draw(|frame| view(&model, frame))?;

        if let Some(message) = handle_event()? {
            update(&mut model, message);
        }
    }
    Ok(())
}

// Translate terminal input into a Message. Waits at most one frame, so the
// loop keeps redrawing even with no input.
fn handle_event() -> Result<Option<Message>> {
    if !event::poll(FRAME_TIME)? {
        return Ok(None);
    }
    if let Event::Key(key) = event::read()? {
        if key.kind != KeyEventKind::Press {
            // react to key press
            return Ok(None);
        }
        let ctrl_c =
            key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c');
        if ctrl_c || matches!(key.code, KeyCode::Char('q') | KeyCode::Esc) {
            // if ctrl+c or q or esc pressed, send quit message
            return Ok(Some(Message::Quit));
        }
    }
    Ok(None)
}

// Based off the message received update app state
fn update(model: &mut Model, msg: Message) {
    match msg {
        Message::Quit => model.running = false,
    }
}

// Actual rendering of the UI. For now it just draws a header, footer, and placeholder for the visualizer.
// Pulls info from our model to display the visualizer and other info in the future.
fn view(_model: &Model, frame: &mut Frame) {
    let [header, body, footer] = Layout::vertical([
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

    // Placeholder: the visualizer (bar chart / waveform) will be rendered here.
    frame.render_widget(
        Paragraph::new("visualizer goes here")
            .alignment(Alignment::Center)
            .block(Block::bordered().title(" Visualizer ")),
        body,
    );

    frame.render_widget(
        Paragraph::new("q / Esc: quit").style(Style::new().fg(Color::DarkGray)),
        footer,
    );
}
