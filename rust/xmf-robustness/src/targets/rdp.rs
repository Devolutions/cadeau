//! The graphics of RDP, with sequences of messages.

use xmf_rdp::{
    parameter_sets, AuxiliaryView, Client, ClientConfig, Codec, MainChroma, Message, Quality, Rect, Region, Server,
    ServerConfig, ServerMessage, Source, Surface, VideoDecoder,
};

use crate::input::{Input, Packets};
use crate::seeds;

const CODECS: [Codec; 3] = [Codec::Avc420, Codec::Avc444, Codec::Avc444V2];
/// Bits of the byte of a packet: the codec, and whether the surface is smaller or larger than the pictures.
const CODEC: u8 = 3;
const SMALL: u8 = 4;
const LARGE: u8 = 8;

const MAX_PIXELS: u64 = 1 << 16;
const BYTES_PER_PIXEL: usize = 4;
/// Bytes after each row.
const PADDING: usize = 4;
/// What the surface has before the first message. The client writes 255 for alpha.
const NOT_DRAWN: u8 = 3;

struct Screen {
    width: usize,
    height: usize,
    data: Vec<u8>,
}

impl Screen {
    fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            data: vec![NOT_DRAWN; (width * BYTES_PER_PIXEL + PADDING) * height],
        }
    }

    fn stride(&self) -> usize {
        self.width * BYTES_PER_PIXEL + PADDING
    }

    /// Returns whether the message is valid, and checks that only its regions are drawn.
    fn draw(&mut self, client: &mut Client, codec: Codec, message: &[u8]) -> bool {
        let stride = self.stride();
        let before = self.data.clone();
        let surface = Surface {
            data: &mut self.data,
            stride,
            width: self.width,
            height: self.height,
        };
        let drawn = client.decode(codec, message, surface);
        let (is_valid, drawn) = (drawn.is_ok(), drawn.unwrap_or_default());
        let mut expected = vec![false; self.width * self.height];
        for rect in drawn {
            for row in expected.chunks_mut(self.width).skip(rect.y).take(rect.height) {
                row[rect.x..rect.x + rect.width].fill(true);
            }
        }
        let rows = self.data.chunks(stride).zip(before.chunks(stride));
        for ((row, before), expected) in rows.zip(expected.chunks(self.width)) {
            let end = self.width * BYTES_PER_PIXEL;
            assert_eq!(row[end..], before[end..]);
            let pixels = row[..end].chunks(BYTES_PER_PIXEL).zip(before.chunks(BYTES_PER_PIXEL));
            for ((pixel, before), &is_drawn) in pixels.zip(expected) {
                assert!(if is_drawn { pixel[3] == 255 } else { pixel == before });
            }
        }
        is_valid
    }
}

/// Reads a message, writes it again, and compares.
fn check_format(codec: Codec, data: &[u8]) {
    let Ok(message) = Message::parse(codec, data) else {
        return;
    };
    let regions = |view: xmf_rdp::View<'_>| -> Vec<Region> { view.regions().collect() };
    let mut written = Vec::new();
    let result = match message {
        Message::Main(view) => Message::write_main(codec, &regions(view), view.stream(), &mut written),
        Message::Auxiliary(view) => Message::write_auxiliary(codec, &regions(view), view.stream(), &mut written),
        Message::Both { main, auxiliary } => Message::write_both(
            codec,
            (&regions(main), main.stream()),
            (&regions(auxiliary), auxiliary.stream()),
            &mut written,
        ),
    };
    // The quality of a region can be too large, or the field for it can have a bit without a meaning.
    if result.is_err() {
        assert!(written.is_empty());
        return;
    }
    let again = Message::parse(codec, &written).expect("the message is valid");
    let views = |message| match message {
        Message::Main(view) => (0, vec![(regions(view), view.stream().to_vec())]),
        Message::Auxiliary(view) => (1, vec![(regions(view), view.stream().to_vec())]),
        Message::Both { main, auxiliary } => {
            let views = [main, auxiliary];
            (2, views.map(|view| (regions(view), view.stream().to_vec())).to_vec())
        }
    };
    assert_eq!(views(message), views(again));
}

/// Reads the bytes as a video in its own channel.
fn check_video(data: &[u8]) {
    let sets = parameter_sets(data);
    assert_eq!(parameter_sets(&sets), sets);
    let Ok(mut decoder) = VideoDecoder::new(&sets, MAX_PIXELS) else {
        return;
    };
    if let Ok(Some(frame)) = decoder.decode(data) {
        let (width, height) = (frame.width(), frame.height());
        let stride = width * BYTES_PER_PIXEL;
        let mut pixels = vec![0; stride * height];
        let surface = Surface {
            data: &mut pixels,
            stride,
            width,
            height,
        };
        frame.draw(surface).expect("the surface has the size of the picture");
        assert!(pixels.chunks(BYTES_PER_PIXEL).all(|pixel| pixel[3] == 255));
    }
}

pub(super) fn client(data: &[u8]) {
    let mut input = Input(data);
    let mut config = ClientConfig::default();
    config.max_pixels = MAX_PIXELS;
    config.main_chroma = [MainChroma::Detect, MainChroma::Average, MainChroma::First][usize::from(input.byte() % 3)];
    let mut client = Client::new(config.clone());
    let (width, height) = seeds::RDP_SIZE;
    for (kind, message) in Packets(input) {
        let codec = CODECS[usize::from(kind & CODEC) % CODECS.len()];
        check_format(codec, message);
        check_video(message);
        let (width, height) = match kind & (SMALL | LARGE) {
            SMALL => (width - 21, height - 15),
            LARGE => (width + 40, height + 7),
            _ => (width, height),
        };
        Screen::new(width, height).draw(&mut client, codec, message);
    }

    // After any message, a stream that starts with a key frame gives the right pictures.
    if config.main_chroma == MainChroma::Detect {
        client.reset(); // It remembers what it found.
    }
    let show = |client: &mut Client| {
        let screens = seeds::clean::rdp().into_iter().map(|message| {
            let mut screen = Screen::new(width, height);
            assert!(screen.draw(client, Codec::Avc444, &message));
            screen.data
        });
        screens.collect::<Vec<_>>()
    };
    assert!(show(&mut client) == show(&mut Client::new(config)));
}

/// Largest difference between a surface with large areas of one color and what the client shows.
const MAX_ERROR: u8 = 20;
/// Longest side of the surface of [`server`].
const MAX_LEN: usize = 90;

/// Draws in a surface, encodes the changes, and compares what a client shows.
pub(super) fn server(data: &[u8]) {
    let mut input = Input(data);
    let codec = CODECS[usize::from(input.byte()) % CODECS.len()];
    let (width, height) = (1 + input.below(MAX_LEN), 1 + input.below(MAX_LEN));
    let mut config = ServerConfig::new(width, height, codec);
    let options = input.byte();
    if options & 1 != 0 {
        config.auxiliary_view = AuxiliaryView::WhenStill;
    }
    // Without a fixed quality, or with details in the colors, only the regions are checked.
    let mut is_exact = options & 6 != 0;
    config.quality = if is_exact {
        Quality::Quantizer(1)
    } else {
        Quality::Bitrate(50_000 + u32::from(input.u16()) * 16)
    };
    config.threads = 1 + u32::from(options >> 3 & 1);
    let mut server = Server::new(config).expect("the settings are valid");

    let stride = width * BYTES_PER_PIXEL + PADDING;
    let mut pixels = vec![200; stride * height];
    let (mut client, mut screen) = (Client::default(), Screen::new(width, height));
    let show = |client: &mut Client, screen: &mut Screen, message: ServerMessage<'_>| {
        assert!(screen.draw(client, codec, message.data));
        let ServerMessage { bounds, .. } = message;
        assert!(bounds.x + bounds.width <= width && bounds.y + bounds.height <= height);
    };
    let mut time = 0;
    let mut changed = Vec::new();
    for _ in 0..64 {
        if input.0.is_empty() {
            break;
        }
        time += i64::from(input.byte());
        match input.byte() % 8 {
            0 => server.request_key_frame(),
            // Another client.
            1 => {
                server.request_key_frame();
                (client, screen) = (Client::default(), Screen::new(width, height));
            }
            2 => {
                if let Some(message) = server.refine(time).expect("there is enough memory") {
                    show(&mut client, &mut screen, message);
                }
            }
            3 => {
                let source = Source {
                    data: &pixels,
                    stride,
                    width,
                    height,
                };
                let message = server.encode(source, &changed, time).expect("the source is valid");
                if let Some(message) = message {
                    show(&mut client, &mut screen, message);
                }
                changed.clear();
            }
            kind => {
                let [x, y, right, bottom] = [width, height, width, height].map(|len| input.below(len + 1));
                let is_rough = kind == 7;
                is_exact &= !is_rough;
                // The colors of 2x2 pixels are the same, except in rough areas.
                let even = |value: usize| if is_rough { value } else { value & !1 };
                let (x, y) = (even(x.min(right)), even(y.min(bottom)));
                let rect = Rect {
                    x,
                    y,
                    width: right.max(x) - x,
                    height: bottom.max(y) - y,
                };
                let end = |end: usize, len: usize| if is_rough { end } else { end.next_multiple_of(2) }.min(len);
                let rect = Rect {
                    width: end(rect.x + rect.width, width) - rect.x,
                    height: end(rect.y + rect.height, height) - rect.y,
                    ..rect
                };
                let color = [input.byte(), input.byte(), input.byte(), input.byte()];
                for (i, row) in pixels.chunks_mut(stride).skip(rect.y).take(rect.height).enumerate() {
                    let row = &mut row[rect.x * BYTES_PER_PIXEL..][..rect.width * BYTES_PER_PIXEL];
                    for (j, pixel) in row.chunks_mut(BYTES_PER_PIXEL).enumerate() {
                        let noise = if is_rough {
                            ((i * 7) ^ (j * 13)).to_le_bytes()[0]
                        } else {
                            0
                        };
                        pixel.copy_from_slice(&color.map(|value| value ^ noise));
                    }
                }
                changed.push(rect);
            }
        }
    }

    let source = Source {
        data: &pixels,
        stride,
        width,
        height,
    };
    let message = server.encode(source, &changed, time + 40).expect("the source is valid");
    if let Some(message) = message {
        show(&mut client, &mut screen, message);
    }
    if let Some(message) = server.refine(time + 80).expect("there is enough memory") {
        show(&mut client, &mut screen, message);
    }
    if is_exact {
        assert!(!server.can_refine());
        for (row, shown) in pixels.chunks(stride).zip(screen.data.chunks(stride)) {
            let row = row[..width * BYTES_PER_PIXEL].chunks(BYTES_PER_PIXEL);
            for (pixel, shown) in row.zip(shown.chunks(BYTES_PER_PIXEL)) {
                let is_close = pixel[..3].iter().zip(shown).all(|(a, b)| a.abs_diff(*b) <= MAX_ERROR);
                assert!(is_close, "{pixel:?} is shown as {shown:?}");
            }
        }
    }
}
