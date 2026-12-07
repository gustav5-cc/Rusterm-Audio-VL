use anyhow::{Result, anyhow, bail};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample};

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

    println!("Listening... press Enter to quit.");
    std::io::stdin().read_line(&mut String::new())?;
    Ok(()) // dropping the stream stops capture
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

    println!("len={:5} peak={peak:.4} first={first:+.4?}", data.len());
}
