//! The pictures croft puts on the screen: icons, previews, its logo. It sends
//! them by the kitty graphics protocol, of which this reads the part croft
//! writes: a PNG shown at the cursor over a number of cells, and its removal.

use std::sync::Arc;

use base64::Engine as _;
use image::RgbaImage;

/// Below text and any background a cell has of its own; above this and below
/// zero only below text. As the protocol has it.
const BELOW_BACKGROUNDS: i32 = i32::MIN / 2;

/// A picture whose data is longer than this many bytes is not taken.
const LARGEST: usize = 64 << 20;

#[derive(Clone)]
pub struct Picture {
    id: u32,
    placement: u32,
    pub z: i32,
    pub row: usize,
    pub col: usize,
    pub rows: usize,
    pub cols: usize,
    pub image: Arc<RgbaImage>,
    /// Differs for each picture put up, so a copy scaled for the screen is
    /// known to be of this one.
    pub stamp: u64,
}

/// Which of the layers of a cell a picture is under.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layer {
    UnderBackgrounds,
    UnderText,
    OverText,
}

impl Picture {
    pub fn layer(&self) -> Layer {
        match self.z {
            z if z < BELOW_BACKGROUNDS => Layer::UnderBackgrounds,
            z if z < 0 => Layer::UnderText,
            _ => Layer::OverText,
        }
    }
}

/// The pictures up now, lowest first.
#[derive(Default)]
pub struct Pictures {
    up: Vec<Picture>,
    /// A picture still arriving: its first piece's keys, and the data so far.
    coming: Option<(Keys, Vec<u8>)>,
    stamps: u64,
}

impl Pictures {
    pub fn up(&self) -> &[Picture] {
        &self.up
    }

    pub fn clear(&mut self) {
        self.up.clear();
        self.coming = None;
    }

    /// Read the inside of an APC string, with the cursor at `(row, col)`.
    /// What is not a picture command is let be.
    pub fn command(&mut self, apc: &[u8], (row, col): (usize, usize)) {
        let Some(command) = apc.strip_prefix(b"G") else {
            return;
        };
        let cut = command.iter().position(|&b| b == b';');
        let (keys, data) = match cut {
            Some(i) => (&command[..i], &command[i + 1..]),
            None => (command, &[][..]),
        };
        let keys = Keys::read(keys);
        let (keys, data) = match self.coming.take() {
            // The later pieces of a picture say only whether more come.
            Some((first, mut so_far)) if keys.action.is_none() => {
                so_far.extend_from_slice(data);
                let more = keys.more;
                (Keys { more, ..first }, so_far)
            }
            _ => (keys, data.to_vec()),
        };
        if data.len() > LARGEST {
            return;
        }
        if keys.more {
            self.coming = Some((keys, data));
            return;
        }
        match keys.action {
            Some(b'T') => self.show(&keys, &data, (row, col)),
            Some(b'd') if keys.delete.is_some_and(|d| d.eq_ignore_ascii_case(&b'i')) => {
                self.up.retain(|p| p.id != keys.id);
            }
            Some(b'd') => self.up.clear(),
            _ => {}
        }
    }

    fn show(&mut self, keys: &Keys, data: &[u8], (row, col): (usize, usize)) {
        let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(data) else {
            return;
        };
        let Ok(image) = image::load_from_memory(&bytes) else {
            return;
        };
        self.stamps += 1;
        let picture = Picture {
            id: keys.id,
            placement: keys.placement,
            z: keys.z,
            row,
            col,
            rows: keys.rows.max(1).into(),
            cols: keys.cols.max(1).into(),
            image: Arc::new(image.into_rgba8()),
            stamp: self.stamps,
        };
        self.up
            .retain(|p| (p.id, p.placement) != (picture.id, picture.placement));
        let above = self.up.partition_point(|p| p.z <= picture.z);
        self.up.insert(above, picture);
    }
}

/// A command's keys, those croft uses.
#[derive(Clone, Default)]
struct Keys {
    action: Option<u8>,
    delete: Option<u8>,
    id: u32,
    placement: u32,
    cols: u16,
    rows: u16,
    z: i32,
    more: bool,
}

impl Keys {
    fn read(keys: &[u8]) -> Self {
        let mut read = Keys::default();
        for pair in String::from_utf8_lossy(keys).split(',') {
            let Some((key, value)) = pair.split_once('=') else {
                continue;
            };
            match key {
                "a" => read.action = value.bytes().next(),
                "d" => read.delete = value.bytes().next(),
                "i" => read.id = value.parse().unwrap_or_default(),
                "p" => read.placement = value.parse().unwrap_or_default(),
                "c" => read.cols = value.parse().unwrap_or_default(),
                "r" => read.rows = value.parse().unwrap_or_default(),
                "z" => read.z = value.parse().unwrap_or_default(),
                "m" => read.more = value == "1",
                _ => {}
            }
        }
        read
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png() -> String {
        let mut bytes = Vec::new();
        let image = RgbaImage::from_pixel(2, 2, image::Rgba([1, 2, 3, 255]));
        image::DynamicImage::ImageRgba8(image)
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    #[test]
    fn a_picture_comes_in_pieces_is_replaced_and_goes() {
        let mut pictures = Pictures::default();
        let png = png();
        let (a, b) = png.split_at(8);
        let first = format!("Gf=100,a=T,c=4,r=2,C=1,q=2,i=7,p=7,m=1;{a}");
        pictures.command(first.as_bytes(), (9, 9));
        assert!(pictures.up().is_empty(), "half of it");
        pictures.command(format!("Gm=0;{b}").as_bytes(), (3, 5));
        let up = &pictures.up()[0];
        assert_eq!((up.row, up.col, up.rows, up.cols), (3, 5, 2, 4));
        assert_eq!(up.image.get_pixel(1, 1).0, [1, 2, 3, 255]);
        assert_eq!(up.layer(), Layer::OverText);

        // The same one again takes its place; one with a low z goes under.
        let again = format!("Gf=100,a=T,c=1,r=1,i=7,p=7,m=0;{png}");
        pictures.command(again.as_bytes(), (0, 0));
        let under = format!("Gf=100,a=T,c=1,r=1,i=8,p=8,z=-2000000000,m=0;{png}");
        pictures.command(under.as_bytes(), (1, 1));
        let ids: Vec<u32> = pictures.up().iter().map(|p| p.id).collect();
        assert_eq!(ids, [8, 7]);
        assert_eq!(pictures.up()[0].layer(), Layer::UnderBackgrounds);

        pictures.command(b"Ga=d,d=i,i=7,q=2", (0, 0));
        assert_eq!(pictures.up().len(), 1);
        pictures.command(b"Ga=d,d=a,q=2", (0, 0));
        assert!(pictures.up().is_empty());
        pictures.command(b"Gf=100,a=T,i=1;not a picture", (0, 0));
        assert!(pictures.up().is_empty());
    }
}
