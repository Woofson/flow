//! Captures and encodes for one client, in the part of a host that has the screen.

use std::{error::Error, time::Duration};

use flow_proto::link::Frame;

use crate::{
    capture::{self, Capture, CapturedFrame},
    encode::Encoder,
    link::Show,
};

/// Why a stream ended without an error on this side.
#[derive(Debug)]
pub enum End {
    /// The client left, or its connection broke.
    Gone(String),
    /// `stop` said so.
    Stopped,
}

/// Whether a client that wants one of `every` pictures does not want this one, unless it
/// turns out to be the last one for now. This goes by time and not by counting, because
/// the pictures may come more slowly than the screen, which has one in `one`, could show.
fn too_early(every: u32, one: Duration, shown: Duration, last: Duration, now: Duration) -> bool {
    let next = last + one * every;
    every > 1 && shown + one / 2 < next && now < next + one / 2
}

fn shown_at(info: &capture::FrameInfo) -> Duration {
    info.presented.map_or(info.ready, |p| p.min(info.ready))
}

/// Sends what `capture` sees until the client leaves or `stop` returns true. The encoder
/// must have been made with the bitrate from `Show::bits_per_second`.
///
/// Late frames are never queued. While the last ones are still waiting to leave, only
/// the newest picture is kept, and it is not encoded before there is room. The same
/// happens to pictures that come too soon for a client that wants fewer.
pub fn stream<C, E>(
    show: &Show,
    capture: &mut C,
    encoder: &mut E,
    mut stop: impl FnMut() -> bool,
) -> Result<End, Box<dyn Error>>
where
    C: Capture<Error: 'static>,
    E: Encoder<Image = <C::Frame as CapturedFrame>::Image, Error: 'static>,
{
    let now = show.now;
    let one = Duration::from_secs(1) / show.mode.refresh_hz();
    let mut bits = show.bits_per_second();
    let mut counts = show.counts.get();
    // This encoder has a picture that it can repeat.
    let mut has_one = false;
    let mut last_shown = Duration::ZERO;
    let mut newest: Option<C::Frame> = None;
    loop {
        if stop() {
            return Ok(End::Stopped);
        }
        if let Some(reason) = show.end_reason() {
            return Ok(End::Gone(reason));
        }
        let wait = if newest.is_some() { 1 } else { 10 };
        let next = capture.next_frame(Duration::from_millis(wait))?;
        let state = show.state();
        let every = u32::from(state.every.max(1));
        if let Some(frame) = next
            && newest.replace(frame).is_some()
        {
            if every > 1 {
                counts.left_out += 1;
            } else {
                counts.skipped += 1;
            }
        }
        if state.bits != bits {
            bits = state.bits;
            encoder.set_bitrate(bits)?;
        }
        if state.busy || state.taken != counts.sent {
            continue;
        }
        let start = now();
        // A slow client often needs a keyframe. Sending it at once would only make things
        // worse, so it waits for its turn too.
        let shown = newest.as_ref().map(|frame| shown_at(&frame.info()));
        if (shown.is_some() || state.key)
            && too_early(every, one, shown.unwrap_or(start), last_shown, start)
        {
            continue;
        }
        let frame = newest.take();
        let mut times = Frame {
            shown: start,
            ready: start,
            start,
            skipped: counts.skipped,
            left_out: counts.left_out,
            again: frame.is_none(),
            ..Default::default()
        };
        let encoded = match &frame {
            Some(frame) => {
                let info = frame.info();
                times.capture = info.presented.and_then(|p| info.ready.checked_sub(p));
                times.shown = shown_at(&info);
                times.ready = info.ready;
                encoder.encode(frame.image(), state.key)?
            }
            // The picture is still, but the client has lost it.
            None if state.key && has_one => encoder.repeat(true)?,
            None => continue,
        };
        last_shown = times.shown;
        times.done = now();
        times.copy = encoded.import_time;
        times.encode = encoded.encode_time;
        times.key = encoded.key;
        if let Err(error) = show.send(&times, encoded.data) {
            let gone = show.end_reason().map(End::Gone);
            return gone.ok_or_else(|| error.into());
        }
        has_one = true;
        counts.sent = counts.sent.wrapping_add(1);
        show.counts.set(counts);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pictures that come `apart`, on a screen with 8 ms for each, looked at every ms.
    fn sent(every: u32, apart: u64, count: u64) -> Vec<u64> {
        let ms = Duration::from_millis;
        let (mut sent, mut last, mut held) = (Vec::new(), ms(0), None);
        for now in 1000..1000 + apart * count + 100 {
            let picture = (now - 1000) / apart;
            if (now - 1000) % apart == 0 && picture < count {
                held = Some((picture, ms(now)));
            }
            if let Some((picture, shown)) = held
                && !too_early(every, ms(8), shown, last, ms(now))
            {
                (held, last) = (None, shown);
                sent.push(picture);
            }
        }
        sent
    }

    #[test]
    fn a_slow_client_gets_even_steps_and_the_last_picture() {
        assert_eq!(sent(1, 8, 5), [0, 1, 2, 3, 4]);
        assert_eq!(sent(2, 8, 7), [0, 2, 4, 6]);
        assert_eq!(sent(2, 8, 8), [0, 2, 4, 6, 7]);
        assert_eq!(sent(4, 8, 8), [0, 4, 7]);
        // A game that is this slow anyway loses nothing.
        assert_eq!(sent(2, 16, 5), [0, 1, 2, 3, 4]);
        assert_eq!(sent(2, 17, 5), [0, 1, 2, 3, 4]);
    }
}
