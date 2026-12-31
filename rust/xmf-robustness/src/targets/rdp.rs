//! The graphics of RDP, with sequences of messages.

use xmf_rdp::{Client, ClientConfig, Codec, MainChroma, Message, Region, Surface};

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
/// Alpha of the pixels that are not drawn. The client writes 255.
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
        for (row, expected) in self.data.chunks(stride).zip(expected.chunks(self.width)) {
            let (pixels, padding) = row.split_at(self.width * BYTES_PER_PIXEL);
            assert!(padding.iter().all(|&byte| byte == NOT_DRAWN));
            for (pixel, &is_drawn) in pixels.chunks(BYTES_PER_PIXEL).zip(expected) {
                assert_eq!(pixel[3] == 255, is_drawn);
                assert!(is_drawn || pixel == [NOT_DRAWN; 4]);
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
