//! Alternate image targets for the Linux/X11 composer. Keep this separate from
//! arboard's established text, file and PNG paths. A clipboard owner may never
//! answer, may lie about INCR size, or may disappear mid-transfer.

use image::{ImageDecoder, ImageFormat, ImageReader, Limits};
use std::io::Cursor;
use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ConnectionExt, CreateWindowAux, EventMask, GetPropertyReply, Property, Window,
    WindowClass,
};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::{COPY_DEPTH_FROM_PARENT, CURRENT_TIME, NONE};

const OWNER_TIMEOUT: Duration = Duration::from_millis(200);
const MAX_RAW: usize = 16 * 1024 * 1024;
const MAX_TARGETS: usize = 4096;
const MAX_EDGE: u32 = 8192;
const MAX_PIXELS: u64 = 16 * 1024 * 1024;
const MAX_DECODED: u64 = 64 * 1024 * 1024;
const FORMATS: &[(&str, ImageFormat)] = &[
    ("image/x-png", ImageFormat::Png),
    ("image/jpeg", ImageFormat::Jpeg),
    ("image/webp", ImageFormat::WebP),
    ("image/bmp", ImageFormat::Bmp),
    ("image/x-bmp", ImageFormat::Bmp),
    ("image/x-MS-bmp", ImageFormat::Bmp),
];

pub(super) fn read_picture() -> Option<Vec<u8>> {
    let (conn, screen) = x11rb::connect(None).ok()?;
    let win = conn.generate_id().ok()?;
    // Use a private, unmapped requestor; dropping the connection destroys it
    // and stops an unfinished INCR without leaving a callback or worker behind.
    conn.create_window(
        COPY_DEPTH_FROM_PARENT,
        win,
        conn.setup().roots[screen].root,
        0,
        0,
        1,
        1,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
    )
    .ok()?
    .check()
    .ok()?;
    let atom = |name: &str| {
        Some(
            conn.intern_atom(true, name.as_bytes())
                .ok()?
                .reply()
                .ok()?
                .atom,
        )
    };
    let reader = Selection {
        conn: &conn,
        win,
        clipboard: atom("CLIPBOARD")?,
        incr: atom("INCR")?,
        deadline: Instant::now() + OWNER_TIMEOUT,
    };
    if reader.clipboard == NONE {
        return None;
    }
    let targets = reader.request(
        atom("TARGETS")?,
        AtomEnum::ATOM.into(),
        32,
        MAX_TARGETS,
        false,
    )??;
    let mut budget = MAX_RAW;
    for &(mime, format) in FORMATS {
        let ty = atom(mime)?;
        if ty == NONE || !targets.chunks_exact(4).any(|word| word == ty.to_ne_bytes()) {
            continue;
        }
        // A refusal can fall through to another target; an interrupted or
        // malformed transfer aborts this connection (late replies cannot mix).
        let Some(data) = reader.request(ty, ty, 8, budget, true)? else {
            continue;
        };
        budget -= data.len();
        if let Some(png) = decode(&data, format) {
            return Some(png);
        }
        if budget == 0 {
            break;
        }
    }
    None
}

struct Selection<'a> {
    conn: &'a RustConnection,
    win: Window,
    clipboard: Atom,
    incr: Atom,
    deadline: Instant,
}

// A predefined atom used only as a property name on our private window.
const PROP: AtomEnum = AtomEnum::STRING;

impl Selection<'_> {
    fn wait<T>(&self, mut inspect: impl FnMut(Event) -> Option<T>) -> Option<T> {
        while Instant::now() < self.deadline {
            match self.conn.poll_for_event().ok()? {
                Some(event) => {
                    if let Some(value) = inspect(event) {
                        return Some(value);
                    }
                }
                None => {
                    // Await readability on the worker, rather than paying a
                    // sleep quantum for each INCR chunk under the same limit.
                    let left = self.deadline.checked_duration_since(Instant::now())?;
                    let mut socket = libc::pollfd {
                        fd: self.conn.stream().as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    // SAFETY: socket is one initialized pollfd and the borrowed
                    // X11 connection keeps its descriptor open for the call.
                    let result = unsafe {
                        libc::poll(&mut socket, 1, left.as_nanos().div_ceil(1_000_000) as i32)
                    };
                    if result == 0
                        || (result < 0
                            && std::io::Error::last_os_error().kind()
                                != std::io::ErrorKind::Interrupted)
                        || socket.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0
                    {
                        return None;
                    }
                }
            }
        }
        None
    }

    fn property(&self, delete: bool, max: usize) -> Option<GetPropertyReply> {
        let reply = self
            .conn
            .get_property(
                delete,
                self.win,
                PROP,
                AtomEnum::ANY,
                0,
                max.div_ceil(4) as u32,
            )
            .ok()?
            .reply()
            .ok()?;
        (reply.bytes_after == 0 && reply.value.len() <= max).then_some(reply)
    }

    /// None means abandon this selection (timeout, limit, or bad protocol).
    /// Some(None) means the owner refused just this format.
    fn request(
        &self,
        target: Atom,
        ty: Atom,
        format: u8,
        limit: usize,
        allow_incr: bool,
    ) -> Option<Option<Vec<u8>>> {
        if target == NONE || Instant::now() >= self.deadline {
            return None;
        }
        self.conn
            .convert_selection(self.win, self.clipboard, target, PROP, CURRENT_TIME)
            .ok()?;
        self.conn.flush().ok()?;
        let prop = self.wait(|event| match event {
            Event::SelectionNotify(e)
                if e.requestor == self.win
                    && e.selection == self.clipboard
                    && e.target == target =>
            {
                Some(e.property)
            }
            _ => None,
        })?;
        if prop == NONE {
            return Some(None);
        }
        if prop != u32::from(PROP) {
            return None;
        }

        // Query metadata first. The server sends no payload for a zero-length
        // request; bound the second reply too in case the property changes.
        let info = self
            .conn
            .get_property(false, self.win, PROP, AtomEnum::ANY, 0, 0)
            .ok()?
            .reply()
            .ok()?;
        if allow_incr
            && self.incr != NONE
            && info.type_ == self.incr
            && info.format == 32
            && info.bytes_after == 4
        {
            let announce = self.property(true, 4)?;
            if announce.type_ != self.incr
                || announce.format != 32
                || announce.value32()?.next()? as usize > limit
            {
                return None;
            }
            let mut bytes = Vec::new();
            loop {
                self.wait(|event| match event {
                    Event::PropertyNotify(e)
                        if e.window == self.win
                            && e.atom == u32::from(PROP)
                            && e.state == Property::NEW_VALUE =>
                    {
                        Some(())
                    }
                    _ => None,
                })?;
                let part = self.property(true, limit - bytes.len())?;
                if part.type_ != ty || part.format != format {
                    return None;
                }
                if part.value.is_empty() {
                    return Some(Some(bytes));
                }
                let needed = bytes.len() + part.value.len();
                if needed > bytes.capacity() {
                    // Bound geometric growth too, not just the occupied bytes.
                    let capacity = needed.max(bytes.capacity().saturating_mul(2)).min(limit);
                    bytes.try_reserve_exact(capacity - bytes.len()).ok()?;
                }
                bytes.extend(part.value);
            }
        } else {
            if info.type_ != ty || info.format != format || info.bytes_after as usize > limit {
                return None;
            }
            let reply = self.property(true, info.bytes_after as usize)?;
            (reply.type_ == ty && reply.format == format).then_some(Some(reply.value))
        }
    }
}

fn decode(data: &[u8], format: ImageFormat) -> Option<Vec<u8>> {
    if data.is_empty() || data.len() > MAX_RAW {
        return None;
    }
    // For extended WebP the codec can allocate for a nested VP8 frame
    // before comparing its dimensions against the advertised canvas. Only
    // accept simple, single-frame VP8/VP8L here, with no separate canvas.
    if format == ImageFormat::WebP && !matches!(data.get(12..16), Some(b"VP8 " | b"VP8L")) {
        return None;
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_EDGE);
    limits.max_image_height = Some(MAX_EDGE);
    limits.max_alloc = Some(MAX_DECODED);
    let mut reader = ImageReader::with_format(Cursor::new(data), format);
    reader.limits(limits);
    let decoder = reader.into_decoder().ok()?;
    let (width, height) = decoder.dimensions();
    // Codec allocation limits are best-effort, so independently check pixel
    // count, native decoded bytes, and the RGBA size before reading pixels.
    let pixels = u64::from(width) * u64::from(height);
    if pixels == 0
        || pixels > MAX_PIXELS
        || pixels * 4 > MAX_DECODED
        || decoder.total_bytes() > MAX_DECODED
    {
        return None;
    }
    let rgba = image::DynamicImage::from_decoder(decoder)
        .ok()?
        .into_rgba8();
    super::encode_png(width as usize, height as usize, rgba.into_raw())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jpeg() -> Vec<u8> {
        let img = image::RgbImage::from_pixel(3, 2, image::Rgb([19, 207, 137]));
        let mut bytes = Cursor::new(Vec::new());
        img.write_to(&mut bytes, ImageFormat::Jpeg).unwrap();
        bytes.into_inner()
    }

    #[test]
    fn converts_jpeg_to_png() {
        let png = decode(&jpeg(), ImageFormat::Jpeg).unwrap();
        let img = image::load_from_memory_with_format(&png, ImageFormat::Png)
            .unwrap()
            .to_rgba8();
        assert_eq!(img.dimensions(), (3, 2));
        for (decoded, expected) in img.get_pixel(0, 0).0.into_iter().zip([19u8, 207, 137, 255]) {
            assert!(decoded.abs_diff(expected) <= 6);
        }
    }

    #[test]
    fn rejects_even_a_valid_jpeg_over_the_raw_budget() {
        let mut data = jpeg();
        data.resize(MAX_RAW, 0);
        assert!(decode(&data, ImageFormat::Jpeg).is_some());
        data.push(0);
        assert!(decode(&data, ImageFormat::Jpeg).is_none());
    }

    #[test]
    fn rejects_decoded_pixel_bombs_within_the_edge_limit() {
        let img = image::GrayImage::new(5000, 4000);
        let mut data = Cursor::new(Vec::new());
        img.write_to(&mut data, ImageFormat::Png).unwrap();
        assert!(data.get_ref().len() < MAX_RAW);
        assert!(decode(data.get_ref(), ImageFormat::Png).is_none());
    }

    #[test]
    fn extended_webp_cannot_declare_a_canvas_separately_from_the_frame() {
        let mut data = Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(3, 2, image::Rgba([19, 207, 137, 255]))
            .write_to(&mut data, ImageFormat::WebP)
            .unwrap();
        assert!(decode(data.get_ref(), ImageFormat::WebP).is_some());
        let mut data = data.into_inner();
        data.splice(12..12, *b"VP8X\x0a\0\0\0\0\0\0\0\x02\0\0\x01\0\0");
        let size = (data.len() as u32 - 8).to_le_bytes();
        data[4..8].copy_from_slice(&size);
        assert!(image::load_from_memory_with_format(&data, ImageFormat::WebP).is_ok());
        assert!(decode(&data, ImageFormat::WebP).is_none());
    }
}
