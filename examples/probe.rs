//! V4L2 采集诊断工具（仅 Linux）。
//!
//! 用法：cargo run --example probe -- [/dev/video2]

#[cfg(target_os = "linux")]
fn main() -> anyhow::Result<()> {
    use v4l::Format;
    use v4l::buffer::Type;
    use v4l::io::mmap::Stream as MmapStream;
    use v4l::io::traits::CaptureStream;
    use v4l::prelude::Device;
    use v4l::video::Capture;
    use v4l::video::capture::Parameters;

    let path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "/dev/video2".to_string());
    let device = Device::with_path(&path)?;
    println!("caps: {:?}", device.query_caps()?);

    for format in device.enum_formats()? {
        println!("format: {:?}", format);
    }

    let requested = Format::new(1280, 720, v4l::FourCC::new(b"MJPG"));
    let actual = device.set_format(&requested)?;
    println!("actual: {actual:?}");

    let params = device.set_params(&Parameters::with_fps(30));
    println!("set_params: {params:?}");
    println!("params now: {:?}", device.params());

    let mut stream = MmapStream::with_buffers(&device, Type::VideoCapture, 4)?;
    stream.set_timeout(std::time::Duration::from_millis(500));

    for index in 0..3 {
        match stream.next() {
            Ok((buffer, metadata)) => {
                println!(
                    "frame {index}: {} bytes, bytesused={}, seq={}",
                    buffer.len(),
                    metadata.bytesused,
                    metadata.sequence
                );
            }
            Err(error) => {
                println!("frame {index} error: {error:?}");
                break;
            }
        }
    }

    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("probe example is only supported on Linux");
}
