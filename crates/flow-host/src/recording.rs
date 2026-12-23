//! A video file, and a table with the times of every frame.

use std::{
    fs::File,
    io::{self, BufWriter, Write},
    path::Path,
    time::Duration,
};

use flow_core::encode::Encoded;

const COLUMNS: &str =
    "frame,presented_ms,capture_ms,wait_ms,gpu_copy_ms,encode_ms,total_ms,bytes,key,dropped_before";

pub struct Recording {
    video: BufWriter<File>,
    table: BufWriter<File>,
    pub bytes: u64,
}

/// The times of one frame. `None` where Hyprland gave no usable timestamp.
pub struct Times {
    pub frame: u64,
    /// When it was shown, counted from the start of the recording.
    pub presented: Option<Duration>,
    /// From being shown to being captured.
    pub capture: Option<Duration>,
    /// From being captured until we started to encode it.
    pub wait: Duration,
    /// From being shown to being encoded.
    pub total: Option<Duration>,
    /// Frames dropped between the previous row and this one.
    pub dropped_before: u64,
}

impl Recording {
    /// Creates the video file and the table next to it. Never overwrites a file.
    pub fn create(path: &Path) -> io::Result<Self> {
        let table_path = path.with_extension("csv");
        if table_path == path {
            let message = "the video file must not end in .csv";
            return Err(io::Error::new(io::ErrorKind::InvalidInput, message));
        }
        let create = |path: &Path| {
            File::create_new(path)
                .map(BufWriter::new)
                .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))
        };
        let mut table = create(&table_path)?;
        let video = create(path)?;
        writeln!(table, "{COLUMNS}")?;
        Ok(Self {
            video,
            table,
            bytes: 0,
        })
    }

    pub fn write(&mut self, times: &Times, frame: &Encoded) -> io::Result<()> {
        self.video.write_all(frame.data)?;
        self.bytes += frame.data.len() as u64;
        writeln!(self.table, "{}", row(times, frame))
    }

    /// Writes out what is still in memory, and reports if that fails.
    pub fn finish(mut self) -> io::Result<()> {
        self.video.flush()?;
        self.table.flush()
    }
}

fn row(times: &Times, frame: &Encoded) -> String {
    let ms = |d: Duration| format!("{:.4}", d.as_secs_f64() * 1e3);
    let maybe = |d: Option<Duration>| d.map(ms).unwrap_or_default();
    [
        times.frame.to_string(),
        maybe(times.presented),
        maybe(times.capture),
        ms(times.wait),
        ms(frame.import_time),
        ms(frame.encode_time),
        maybe(times.total),
        frame.data.len().to_string(),
        u8::from(frame.key).to_string(),
        times.dropped_before.to_string(),
    ]
    .join(",")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_match_the_columns() {
        let times = Times {
            frame: 7,
            presented: None,
            capture: Some(Duration::from_micros(250)),
            wait: Duration::ZERO,
            total: None,
            dropped_before: 2,
        };
        let frame = Encoded {
            data: &[1, 2, 3],
            key: true,
            import_time: Duration::from_millis(1),
            encode_time: Duration::from_millis(2),
        };
        let row = row(&times, &frame);
        assert_eq!(row, "7,,0.2500,0.0000,1.0000,2.0000,,3,1,2");
        assert_eq!(row.split(',').count(), COLUMNS.split(',').count());
    }

    #[test]
    fn existing_files_are_kept() {
        let dir = std::env::temp_dir().join(format!("flow-recording-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.h265");
        Recording::create(&path).unwrap().finish().unwrap();
        assert!(Recording::create(&path).is_err());
        assert!(Recording::create(&dir.join("b.csv")).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
