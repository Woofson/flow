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

/// The times of one frame. `None` where the desktop gave no timestamp.
pub struct Times {
    pub frame: u64,
    /// When the recording started. All times are on the same clock.
    pub start: Duration,
    /// When the desktop says it is shown.
    pub presented: Option<Duration>,
    /// When it was captured. The table has the time from being shown to this,
    /// which is negative for a frame that we got before it was shown.
    pub ready: Duration,
    /// From being captured until we started to encode it.
    pub wait: Duration,
    /// From being shown or captured, whichever was first, to being encoded.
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
    let from_to = |a: Duration, b: Duration| {
        let ms = (b.as_nanos() as i128 - a.as_nanos() as i128) as f64 / 1e6;
        format!("{ms:.4}")
    };
    let presented = times.presented;
    [
        times.frame.to_string(),
        presented
            .map(|p| from_to(times.start, p))
            .unwrap_or_default(),
        presented
            .map(|p| from_to(p, times.ready))
            .unwrap_or_default(),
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
        let ms = Duration::from_millis;
        let mut times = Times {
            frame: 7,
            start: ms(1000),
            presented: Some(ms(1010)),
            ready: ms(1012),
            wait: Duration::ZERO,
            total: None,
            dropped_before: 2,
        };
        let frame = Encoded {
            data: &[1, 2, 3],
            key: true,
            import_time: ms(1),
            encode_time: ms(2),
        };
        let shown_first = row(&times, &frame);
        assert_eq!(shown_first, "7,10.0000,2.0000,0.0000,1.0000,2.0000,,3,1,2");
        assert_eq!(shown_first.split(',').count(), COLUMNS.split(',').count());
        times.ready = ms(1007);
        assert!(row(&times, &frame).starts_with("7,10.0000,-3.0000,"));
        times.presented = None;
        assert!(row(&times, &frame).starts_with("7,,,0.0000,"));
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
