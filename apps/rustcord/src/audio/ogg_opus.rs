//! Ogg Opus attachments: demux with Symphonia and decode a packet at a
//! time with libopus. The PCM buffer stays small even for long attachments.
use opus2::{Channels, Decoder};
use rodio::{source::SeekError, Source};
use std::{io::Cursor, num::NonZero, sync::Arc, time::Duration};
use symphonia::core::{
    codecs::CODEC_TYPE_OPUS,
    formats::{FormatOptions, FormatReader, SeekMode, SeekTo},
    io::MediaSourceStream,
    meta::MetadataOptions,
    probe::Hint,
};

const RATE: u32 = 48_000;

pub(super) struct OpusSource {
    reader: Box<dyn FormatReader>,
    track: u32,
    decoder: Decoder,
    channels: NonZero<u16>,
    frames: Option<u64>,
    start_ts: u64,
    audio_start: u64,
    packet_start: Option<u64>,
    skip_until: u64,
    pcm: Vec<f32>,
    pos: usize,
    end: usize,
    exhausted: bool,
}

impl OpusSource {
    pub(super) fn open(bytes: Arc<[u8]>) -> Result<Self, String> {
        let stream = MediaSourceStream::new(Box::new(Cursor::new(bytes)), Default::default());
        let opts = FormatOptions {
            enable_gapless: true,
            ..Default::default()
        };
        let mut reader = symphonia::default::get_probe()
            .format(
                &Hint::new().with_extension("ogg"),
                stream,
                &opts,
                &MetadataOptions::default(),
            )
            .map_err(|e| e.to_string())?
            .format;
        let track = reader
            .tracks()
            .iter()
            .find(|t| t.codec_params.codec == CODEC_TYPE_OPUS)
            .ok_or("No Opus audio track in this Ogg file")?;
        let params = &track.codec_params;
        let head = params
            .extra_data
            .as_deref()
            .filter(|h| h.len() >= 19 && h.starts_with(b"OpusHead"))
            .ok_or("Missing Opus header")?;
        let layout = match (head[9], head[18]) {
            (1, 0) => Channels::Mono,
            (2, 0) => Channels::Stereo,
            _ => return Err("Only mono and stereo Ogg Opus audio are supported".into()),
        };
        let channels = NonZero::new(u16::from(head[9])).expect("mono or stereo");
        let pre_skip = u16::from_le_bytes([head[10], head[11]]);
        let gain = i16::from_le_bytes([head[16], head[17]]);
        let mut decoder = Decoder::new(RATE, layout).map_err(|e| e.to_string())?;
        decoder
            .set_gain(i32::from(gain))
            .map_err(|e| e.to_string())?;
        // Symphonia 0.5's Ogg reader reports the final Opus granule here;
        // the playable frame count excludes the pre-skip in OpusHead.
        let start_ts = params.start_ts;
        let audio_start = start_ts.saturating_add(u64::from(pre_skip));
        let frames = params
            .n_frames
            .map(|n| n.saturating_sub(u64::from(pre_skip)));
        let id = track.id;
        let mut source = Self {
            reader,
            track: id,
            decoder,
            channels,
            frames,
            start_ts,
            audio_start,
            packet_start: Some(start_ts),
            skip_until: audio_start,
            pcm: vec![0.0; 5760 * usize::from(channels.get())],
            pos: 0,
            end: 0,
            exhausted: false,
        };
        if !source.fill()? {
            return Err("Ogg Opus file contains no audio samples".into());
        }
        Ok(source)
    }

    fn fill(&mut self) -> Result<bool, String> {
        self.pos = 0;
        self.end = 0;
        let channels = usize::from(self.channels.get());
        loop {
            let packet = match self.reader.next_packet() {
                Ok(packet) => packet,
                Err(symphonia::core::errors::Error::IoError(e))
                    if e.kind() == std::io::ErrorKind::UnexpectedEof =>
                {
                    return Ok(false)
                }
                Err(e) => return Err(e.to_string()),
            };
            if packet.track_id() != self.track {
                continue;
            }
            // Decode pre-roll as well; only the requested portion is emitted.
            if packet.buf().is_empty() {
                continue;
            }
            let decoded = self
                .decoder
                .decode_float(packet.buf(), &mut self.pcm, false)
                .map_err(|e| e.to_string())?;
            // Count decoded frames from the first packet. Symphonia can infer
            // overlapping timestamps in a one-page clip by treating its end
            // padding as a start delay; OpusHead gives the actual pre-skip.
            let start = self.packet_start.unwrap_or_else(|| packet.ts());
            self.packet_start = Some(start.saturating_add(decoded as u64));
            let target = self.skip_until.saturating_sub(start).min(decoded as u64) as usize;
            let frames = self.frames.map_or(decoded, |n| {
                self.audio_start
                    .saturating_add(n)
                    .saturating_sub(start)
                    .min(decoded as u64) as usize
            });
            if target < frames {
                self.pos = target * channels;
                self.end = frames * channels;
                return Ok(true);
            }
            if frames < decoded {
                return Ok(false);
            }
        }
    }
}

impl Iterator for OpusSource {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        if self.exhausted {
            return None;
        }
        if self.pos == self.end {
            match self.fill() {
                Ok(true) => {}
                Ok(false) => {
                    self.exhausted = true;
                    return None;
                }
                Err(e) => {
                    log::debug!("Ogg Opus packet decode failed: {e}");
                    self.exhausted = true;
                    return None;
                }
            }
        }
        let sample = self.pcm[self.pos];
        self.pos += 1;
        Some(sample)
    }
}

impl Source for OpusSource {
    fn current_span_len(&self) -> Option<usize> {
        None
    }
    fn channels(&self) -> NonZero<u16> {
        self.channels
    }
    fn sample_rate(&self) -> NonZero<u32> {
        NonZero::new(RATE).expect("48 kHz")
    }
    fn total_duration(&self) -> Option<Duration> {
        self.frames.map(|n| {
            Duration::from_secs(n / u64::from(RATE))
                + Duration::from_nanos(n % u64::from(RATE) * 1_000_000_000 / u64::from(RATE))
        })
    }
    fn try_seek(&mut self, pos: Duration) -> Result<(), SeekError> {
        fn seek_error(e: impl std::error::Error + Send + Sync + 'static) -> SeekError {
            SeekError::Other(Arc::new(e))
        }
        let target = (pos.as_nanos().saturating_mul(u128::from(RATE)) / 1_000_000_000)
            .min(u128::from(u64::MAX)) as u64;
        if self.frames.is_some_and(|end| target >= end) {
            self.exhausted = true;
            return Ok(());
        }
        // Start 80 ms early to prime the Opus decoder before the target. For
        // short files always start at the beginning, bypassing page estimates.
        let seek_ts = if target <= 3840 || self.frames.is_some_and(|n| n <= u64::from(RATE)) {
            self.start_ts
        } else {
            self.audio_start.saturating_add(target - 3840)
        };
        self.reader
            .seek(
                SeekMode::Accurate,
                SeekTo::TimeStamp {
                    ts: seek_ts,
                    track_id: self.track,
                },
            )
            .map_err(seek_error)?;
        self.decoder.reset_state().map_err(seek_error)?;
        self.packet_start = (seek_ts == self.start_ts).then_some(self.start_ts);
        self.skip_until = self.audio_start.saturating_add(target);
        self.pos = 0;
        self.end = 0;
        self.exhausted = false;
        Ok(())
    }
}
