//! This computer's clipboard, for the sandbox's clipboard bridge (`sandbox::push_clip`,
//! `sandbox::pull_clip`). noVNC only carries Latin-1 text through its side panel, so text
//! and screenshots are moved with `docker exec` instead.

use std::borrow::Cow;

use anyhow::{Context, Result};

/// What is on a clipboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Clip {
    Text(String),
    /// A picture, as PNG bytes.
    Image(Vec<u8>),
}

impl Clip {
    /// A stable fingerprint, to notice when the clipboard holds something new.
    pub fn hash(&self) -> u64 {
        let (tag, bytes): (u8, &[u8]) = match self {
            Clip::Text(t) => (b't', t.as_bytes()),
            Clip::Image(png) => (b'i', png),
        };
        std::iter::once(tag)
            .chain(bytes.iter().copied())
            .fold(0xcbf2_9ce4_8422_2325, |h, b| {
                (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
            })
    }

    /// A short description for messages: "text (42 characters)", "picture 1280×720".
    pub fn describe(&self) -> String {
        match self {
            Clip::Text(t) => format!("text ({} characters)", t.chars().count()),
            Clip::Image(png) => {
                match image::load_from_memory_with_format(png, image::ImageFormat::Png) {
                    Ok(img) => format!("picture {}×{}", img.width(), img.height()),
                    Err(_) => "picture".to_string(),
                }
            }
        }
    }
}

/// What this computer's clipboard holds: text if there is any (Office apps also add a
/// picture of copied text), else a picture. `None` when it is empty or holds something else.
pub fn read_host() -> Result<Option<Clip>> {
    let mut cb = arboard::Clipboard::new().context("opening the clipboard")?;
    if let Ok(t) = cb.get_text()
        && !t.is_empty()
    {
        return Ok(Some(Clip::Text(t)));
    }
    match cb.get_image() {
        Ok(img) => Ok(Some(Clip::Image(encode_png(
            img.width, img.height, &img.bytes,
        )?))),
        Err(_) => Ok(None),
    }
}

/// Put text or a picture on this computer's clipboard.
///
/// On Linux a copy lasts only as long as the program that made it serves it, so a thread
/// keeps serving it until something else is copied. The returned handle ends then; a
/// command-line run should wait for it. Elsewhere the system keeps the copy: `None`.
pub fn write_host(clip: &Clip) -> Result<Option<std::thread::JoinHandle<()>>> {
    let data = match clip {
        Clip::Text(t) => Data::Text(t.clone()),
        Clip::Image(png) => {
            let img = image::load_from_memory_with_format(png, image::ImageFormat::Png)
                .context("reading the picture")?
                .to_rgba8();
            Data::Image(arboard::ImageData {
                width: img.width() as usize,
                height: img.height() as usize,
                bytes: Cow::Owned(img.into_raw()),
            })
        }
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        use arboard::SetExtLinux;
        let (tx, rx) = std::sync::mpsc::channel();
        let serve = std::thread::spawn(move || {
            let mut cb = match arboard::Clipboard::new() {
                Ok(cb) => cb,
                Err(e) => {
                    let _ = tx.send(Err(e));
                    return;
                }
            };
            let set = cb.set().wait();
            let _ = tx.send(Ok(()));
            // Blocks until something else is copied.
            let _ = match data {
                Data::Text(t) => set.text(t),
                Data::Image(img) => set.image(img),
            };
        });
        rx.recv()
            .context("the clipboard thread stopped")?
            .context("opening the clipboard")?;
        Ok(Some(serve))
    }
    #[cfg(not(all(unix, not(target_os = "macos"))))]
    {
        let mut cb = arboard::Clipboard::new().context("opening the clipboard")?;
        match data {
            Data::Text(t) => cb.set_text(t),
            Data::Image(img) => cb.set_image(img),
        }
        .context("setting the clipboard")?;
        Ok(None)
    }
}

enum Data {
    Text(String),
    Image(arboard::ImageData<'static>),
}

/// A number that changes whenever this computer's clipboard does, cheap enough to poll.
pub fn change_marker() -> u64 {
    #[cfg(windows)]
    {
        // SAFETY: no arguments; it only reads a counter.
        u64::from(unsafe { windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber() })
    }
    #[cfg(not(windows))]
    {
        read_host().ok().flatten().map_or(0, |c| c.hash())
    }
}

fn encode_png(width: usize, height: usize, rgba: &[u8]) -> Result<Vec<u8>> {
    let img = image::RgbaImage::from_raw(width as u32, height as u32, rgba.to_vec())
        .context("the clipboard picture has an unexpected size")?;
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png)
        .context("encoding the picture")?;
    Ok(out.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_round_trip_through_png() {
        let rgba: Vec<u8> = (0..4 * 3 * 2).map(|i| i as u8).collect();
        let png = encode_png(3, 2, &rgba).unwrap();
        assert_eq!(Clip::Image(png.clone()).describe(), "picture 3×2");
        let back = image::load_from_memory_with_format(&png, image::ImageFormat::Png)
            .unwrap()
            .to_rgba8();
        assert_eq!(back.into_raw(), rgba);
    }

    #[test]
    fn hash_tells_text_and_pictures_apart() {
        assert_eq!(Clip::Text("a".into()).hash(), Clip::Text("a".into()).hash());
        assert_ne!(Clip::Text("a".into()).hash(), Clip::Text("b".into()).hash());
        assert_ne!(
            Clip::Text("a".into()).hash(),
            Clip::Image(b"a".to_vec()).hash()
        );
        assert_eq!(
            Clip::Text("سلام 👋".into()).describe(),
            "text (6 characters)"
        );
    }
}
