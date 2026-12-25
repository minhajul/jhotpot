//! Finds the captures that were saved on this Mac. Jhotpot keeps no list or copies of its own: the
//! files are all there is.

use std::collections::HashSet;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::SystemTime;

use objc2_core_foundation::{
    CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType, CFURL,
};
use objc2_foundation::{NSFileManager, NSString, NSURL, NSUserDefaults};
use objc2_image_io::{
    CGImageSource, kCGImagePropertyDPIWidth, kCGImageSourceCreateThumbnailFromImageAlways,
    kCGImageSourceThumbnailMaxPixelSize,
};

use crate::capture::{Shot, to_frame};
use crate::stitch::Frame;
use crate::thumbnail::Thumbnail;

/// How files say who made them, in the PNG itself. Spotlight knows it as their creator.
pub const CREATOR: &str = "Jhotpot";
const FOLDERS: &str = "savedTo";
/// More than anyone looks through.
const LIMIT: usize = 500;

/// A capture in a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Saved {
    pub path: PathBuf,
    pub time: SystemTime,
}

impl Saved {
    pub fn new(path: PathBuf) -> Option<Self> {
        let data = std::fs::metadata(&path).ok()?;
        let time = data.created().or(data.modified()).ok()?;
        data.is_file().then_some(Self { path, time })
    }
}

/// Looks for saved captures, newest first: in the folders that were saved to, and with Spotlight in
/// all others. Takes a moment, so call it from a worker thread.
pub fn find(folders: &[PathBuf]) -> Vec<Saved> {
    let query = format!(
        "kMDItemContentType == 'public.png' && \
         (kMDItemCreator == '{CREATOR}' || kMDItemFSName == 'Jhotpot 20*')"
    );
    let output = Command::new("/usr/bin/mdfind")
        .args(["-0", &query])
        .output();
    let found = output.map_or(Vec::new(), |output| output.stdout);
    let found = found
        .split(|&byte| byte == 0)
        .filter(|path| !path.is_empty());
    let found = found.map(|path| PathBuf::from(String::from_utf8_lossy(path).into_owned()));
    let entries = folders
        .iter()
        .flat_map(std::fs::read_dir)
        .flatten()
        .flatten();
    let in_folders = entries.map(|entry| entry.path());
    let ours = found.chain(in_folders).filter(|path| is_ours(path));
    newest_first(ours.filter_map(Saved::new).collect())
}

/// Folders that captures were saved to, with the one from the settings.
pub fn folders(mut chosen: Vec<PathBuf>) -> Vec<PathBuf> {
    let defaults = NSUserDefaults::standardUserDefaults();
    if let Some(list) = defaults.stringForKey(&NSString::from_str(FOLDERS)) {
        chosen.extend(list.to_string().lines().map(PathBuf::from));
    }
    let mut seen = HashSet::new();
    chosen.retain(|folder| seen.insert(folder.clone()));
    chosen
}

/// Remembers where a capture was saved, to find it again. Only the folder, not the file.
pub fn remember_folder(file: &Path) {
    let Some(folder) = file.parent() else { return };
    let mut all = folders(vec![folder.to_path_buf()]);
    all.truncate(20);
    let list: Vec<_> = all.iter().map(|folder| folder.to_string_lossy()).collect();
    let list = NSString::from_str(&list.join("\n"));
    // SAFETY: a string is a valid type for the defaults.
    unsafe {
        NSUserDefaults::standardUserDefaults()
            .setObject_forKey(Some(&list), &NSString::from_str(FOLDERS));
    }
}

/// Whether Jhotpot made a file: it says so near its start, whatever it is called now. Older ones do
/// not, but have the name that Jhotpot suggests, such as `Jhotpot 2026-12-25 at 11.47.00.png`.
fn is_ours(path: &Path) -> bool {
    if path
        .extension()
        .is_none_or(|extension| !extension.eq_ignore_ascii_case("png"))
    {
        return false;
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    if name.starts_with("Jhotpot 20") {
        return true;
    }
    let mut start = Vec::new();
    let read = File::open(path).and_then(|file| file.take(4096).read_to_end(&mut start));
    let mark = format!("CreatorTool>{CREATOR}<");
    read.is_ok()
        && start
            .windows(mark.len())
            .any(|bytes| bytes == mark.as_bytes())
}

fn newest_first(mut all: Vec<Saved>) -> Vec<Saved> {
    let mut seen = HashSet::new();
    all.retain(|saved| seen.insert(saved.path.clone()));
    all.sort_by(|a, b| b.time.cmp(&a.time).then_with(|| b.path.cmp(&a.path)));
    all.truncate(LIMIT);
    all
}

fn source(path: &Path) -> Option<CFRetained<CGImageSource>> {
    let url = CFURL::from_file_path(path)?;
    // SAFETY: a valid URL and no options.
    unsafe { CGImageSource::with_url(&url, None) }
}

/// Reads a capture. Call it from a worker thread.
pub fn open(path: &Path) -> Result<Shot, String> {
    let failed = || format!("“{}” could not be read.", crate::export::file_name(path));
    let source = source(path).ok_or_else(failed)?;
    // SAFETY: no options. A file without a first image gives `None`.
    let image = unsafe { source.image_at_index(0, None) }.ok_or_else(failed)?;
    let frame = to_frame(&image, None).map_err(|_| failed())?;
    let scale = scale(&source);
    // A map for the long ones; the preview decides whether it is worth its space.
    let map = (frame.height > frame.width).then(|| {
        let mut map = Thumbnail::new(frame.width, 360);
        map.update(&frame.data, 0);
        Arc::new(map.frame())
    });
    Ok(Shot {
        frame: Arc::new(frame),
        scale,
        note: None,
        remark: None,
        map,
    })
}

/// Pixels per point, from the resolution in the file. Ordinary files have 72 dots per inch.
fn scale(source: &CGImageSource) -> f64 {
    // SAFETY: no options. The result is a dictionary with string keys, and the key is a constant.
    let dpi = unsafe {
        source.properties_at_index(0, None).and_then(|properties| {
            let properties =
                CFRetained::cast_unchecked::<CFDictionary<CFString, CFType>>(properties);
            let dpi = properties.get(kCGImagePropertyDPIWidth)?;
            dpi.downcast::<CFNumber>().ok()?.as_f64()
        })
    };
    dpi.map_or(1.0, |dpi| (dpi / 72.0).round().clamp(1.0, 4.0))
}

/// The top of a capture, `width` pixels wide and at most `height` high, without reading all of it
/// at full size.
pub fn thumbnail(path: &Path, width: usize, height: usize) -> Option<Frame> {
    let source = source(path)?;
    // SAFETY: no options for the first image, and options with the documented types for the second.
    let image = unsafe {
        let properties = source.properties_at_index(0, None)?;
        let properties = CFRetained::cast_unchecked::<CFDictionary<CFString, CFType>>(properties);
        let size = |key| properties.get(key)?.downcast::<CFNumber>().ok()?.as_f64();
        let (w, h) = (
            size(objc2_image_io::kCGImagePropertyPixelWidth)?,
            size(objc2_image_io::kCGImagePropertyPixelHeight)?,
        );
        // The limit is for the longer side.
        let longer = (width as f64 * (h / w).max(1.0)).ceil();
        let limit = CFNumber::new_f64(longer);
        let keys = [
            kCGImageSourceCreateThumbnailFromImageAlways,
            kCGImageSourceThumbnailMaxPixelSize,
        ];
        let values: [&CFType; 2] = [CFBoolean::new(true), &limit];
        let options = CFDictionary::from_slices(&keys, &values);
        source.thumbnail_at_index(0, Some(options.as_opaque()))?
    };
    let frame = to_frame(&image, None).ok()?;
    let rows = frame.height.min(height);
    Some(frame.crop(0, 0, frame.width, rows))
}

/// The user can get it back from there.
pub fn move_to_trash(path: &Path) -> Result<(), String> {
    let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
    NSFileManager::defaultManager()
        .trashItemAtURL_resultingItemURL_error(&url, None)
        .map_err(|error| error.localizedDescription().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::{Format, save};
    use std::time::Duration;

    fn directory(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("jhotpot-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    /// Dark at the top, light below.
    fn frame(width: usize, height: usize) -> Arc<Frame> {
        let row = |y: usize| [if y < 100 { 20 } else { 200 }; 4].repeat(width);
        let mut data: Vec<u8> = (0..height).flat_map(row).collect();
        data.as_chunks_mut::<4>()
            .0
            .iter_mut()
            .for_each(|p| p[3] = 255);
        Arc::new(Frame {
            width,
            height,
            data,
        })
    }

    #[test]
    fn a_saved_capture_opens_as_it_was() {
        let folder = directory("open");
        let path = folder.join("a.png");
        let picture = frame(300, 900);
        save(&picture, 2.0, Format::Png, &path).unwrap();
        let shot = open(&path).unwrap();
        assert_eq!(
            (shot.frame.width, shot.frame.height, shot.scale),
            (300, 900, 2.0)
        );
        assert!(shot.frame.data == picture.data);
        assert!(shot.map.is_some());
        let small = thumbnail(&path, 100, 60).unwrap();
        assert_eq!((small.width, small.height), (100, 60));
        assert!(small.row(5)[0] < 60 && small.row(55)[0] > 150);
        std::fs::write(folder.join("b.png"), "not a picture").unwrap();
        assert!(open(&folder.join("b.png")).is_err());
        assert!(thumbnail(&folder.join("b.png"), 100, 60).is_none());
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn finds_its_own_files_in_the_folder() {
        let folder = directory("find");
        let ours = folder.join("Jhotpot 2026-12-25 at 11.47.00.png");
        std::fs::write(&ours, "from before there was a mark").unwrap();
        let renamed = folder.join("holidays.PNG");
        save(&frame(50, 50), 1.0, Format::Png, &renamed).unwrap();
        for other in ["Screenshot 2026-12-25.png", "Jhotpot 2026.pdf", "notes.txt"] {
            std::fs::write(folder.join(other), "").unwrap();
        }
        let found = find(std::slice::from_ref(&folder));
        let here: Vec<_> = found
            .iter()
            .filter(|s| s.path.starts_with(&folder))
            .collect();
        assert_eq!(here.len(), 2);
        assert!(here.iter().all(|s| s.path == ours || s.path == renamed));
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn the_newest_is_first_and_nothing_is_there_twice() {
        let at = |name: &str, seconds| Saved {
            path: name.into(),
            time: SystemTime::UNIX_EPOCH + Duration::from_secs(seconds),
        };
        let all = newest_first(vec![at("a", 1), at("c", 3), at("b", 2), at("a", 1)]);
        assert_eq!(all, [at("c", 3), at("b", 2), at("a", 1)]);
    }
}
