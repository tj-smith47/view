//! The pictures decoded most recently, kept for the next place that shows
//! one of them.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use view_core::model::DecodedImage;

use super::Stamp;

/// How many decoded pictures [`PictureCache`] keeps.
const PICTURES_KEPT: usize = 4;

/// How many bytes of decoded pixels [`PictureCache`] keeps: two 4K RGBA
/// pictures.
const PICTURE_BYTES_KEPT: usize = 64 * 1024 * 1024;

/// The most recently decoded pictures, by the path and the [`Stamp`] they
/// were read at.
///
/// A picture shown in one place (the viewer, the picker's preview, the
/// tree's hover) is shown from here in the next without a second decode,
/// while its file is unchanged. The least recently used one goes once more
/// than four are held or their pixels pass 64 MiB, two 4K RGBA pictures,
/// and a picture larger than that alone is not kept at all.
#[derive(Debug, Default)]
pub struct PictureCache {
    kept: VecDeque<(PathBuf, Stamp, Arc<DecodedImage>)>,
    bytes: usize,
}

impl PictureCache {
    /// The picture decoded from `path` at `stamp`, marked as the most
    /// recently used. One kept at another stamp is not answered and stays
    /// for [`PictureCache::put`] to replace, since the asker may hold the
    /// older stamp.
    pub fn get(&mut self, path: &Path, stamp: Stamp) -> Option<Arc<DecodedImage>> {
        let at = self
            .kept
            .iter()
            .position(|(kept, at, _)| kept == path && *at == stamp)?;
        let entry = self.kept.remove(at)?;
        let image = Arc::clone(&entry.2);
        self.kept.push_back(entry);
        Some(image)
    }

    /// Keeps `image` as the picture decoded from `path` at `stamp`, in
    /// place of one kept from an earlier stamp. One kept from a later stamp
    /// stays, and `image` is not kept.
    pub fn put(&mut self, path: &Path, stamp: Stamp, image: Arc<DecodedImage>) {
        if let Some(at) = self.kept.iter().position(|(kept, ..)| kept == path) {
            if self.kept[at].1.later_than(&stamp) {
                return;
            }
            if let Some((.., old)) = self.kept.remove(at) {
                self.bytes -= old.rgba.len();
            }
        }
        let size = image.rgba.len();
        if size > PICTURE_BYTES_KEPT {
            return;
        }
        self.bytes += size;
        self.kept.push_back((path.to_path_buf(), stamp, image));
        while self.kept.len() > PICTURES_KEPT || self.bytes > PICTURE_BYTES_KEPT {
            let Some((.., old)) = self.kept.pop_front() else {
                break;
            };
            self.bytes -= old.rgba.len();
        }
    }

    /// How many pictures are kept.
    #[must_use]
    pub fn len(&self) -> usize {
        self.kept.len()
    }

    /// Whether no picture is kept.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.kept.is_empty()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn at() -> Stamp {
        Stamp::at(1, 1)
    }

    fn picture(id: u32, bytes: usize) -> Arc<DecodedImage> {
        Arc::new(DecodedImage {
            id,
            width: 1,
            height: 1,
            rgba: Arc::new(vec![0; bytes]),
        })
    }

    fn id(cache: &mut PictureCache, path: &str) -> Option<u32> {
        cache.get(Path::new(path), at()).map(|image| image.id)
    }

    #[test]
    fn the_cache_keeps_the_most_recently_used_pictures_only() {
        let mut cache = PictureCache::default();
        for id in 1..=u32::try_from(PICTURES_KEPT).unwrap() {
            cache.put(Path::new(&format!("{id}.png")), at(), picture(id, 4));
        }
        assert_eq!(id(&mut cache, "1.png"), Some(1));
        cache.put(Path::new("new.png"), at(), picture(99, 4));
        assert_eq!(cache.len(), PICTURES_KEPT);
        assert!(
            id(&mut cache, "2.png").is_none(),
            "the least recently used one was kept"
        );
        assert_eq!(id(&mut cache, "1.png"), Some(1));
        assert_eq!(id(&mut cache, "new.png"), Some(99));
        cache.put(Path::new("1.png"), at(), picture(7, 4));
        assert_eq!(cache.len(), PICTURES_KEPT);
        assert_eq!(id(&mut cache, "1.png"), Some(7));
    }

    #[test]
    fn the_cache_keeps_no_more_pixels_than_its_byte_bound() {
        let mut cache = PictureCache::default();
        let third = PICTURE_BYTES_KEPT / 3;
        for (id, path) in [(1, "a.png"), (2, "b.png"), (3, "c.png")] {
            cache.put(Path::new(path), at(), picture(id, third));
        }
        assert_eq!(cache.len(), 3, "three thirds fit the bound");
        cache.put(Path::new("d.png"), at(), picture(4, third));
        assert_eq!(cache.len(), 3, "a fourth third passes the bound");
        assert!(
            cache.bytes <= PICTURE_BYTES_KEPT,
            "{} bytes kept",
            cache.bytes
        );
        assert_eq!(id(&mut cache, "a.png"), None, "the oldest one was kept");
        assert_eq!(id(&mut cache, "d.png"), Some(4));
    }

    #[test]
    fn a_picture_larger_than_the_bound_is_served_and_not_kept() {
        let mut cache = PictureCache::default();
        cache.put(Path::new("a.png"), at(), picture(1, 4));
        let huge = picture(2, PICTURE_BYTES_KEPT + 1);
        cache.put(Path::new("huge.png"), at(), Arc::clone(&huge));
        assert_eq!(id(&mut cache, "huge.png"), None);
        assert_eq!(
            id(&mut cache, "a.png"),
            Some(1),
            "the huge one evicted a kept one"
        );
        assert_eq!(cache.bytes, 4);
    }

    #[test]
    fn a_picture_kept_at_another_stamp_is_not_answered() {
        let mut cache = PictureCache::default();
        cache.put(Path::new("a.png"), Stamp::at(1, 1), picture(1, 4));
        assert!(cache.get(Path::new("a.png"), Stamp::at(2, 2)).is_none());
        cache.put(Path::new("a.png"), Stamp::at(2, 2), picture(2, 4));
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.bytes, 4);
        assert_eq!(
            cache.get(Path::new("a.png"), Stamp::at(2, 2)).map(|i| i.id),
            Some(2)
        );
    }

    /// A request that opened the file before a rewrite asks with the older
    /// stamp: it finds nothing, and its decode does not displace the newer
    /// picture.
    #[test]
    fn an_older_stamp_never_displaces_a_newer_picture() {
        let mut cache = PictureCache::default();
        cache.put(Path::new("a.png"), Stamp::at(2, 2), picture(2, 4));
        assert!(cache.get(Path::new("a.png"), Stamp::at(1, 1)).is_none());
        cache.put(Path::new("a.png"), Stamp::at(1, 1), picture(1, 4));
        assert_eq!(
            cache.get(Path::new("a.png"), Stamp::at(2, 2)).map(|i| i.id),
            Some(2),
            "the older request dropped or replaced the newer picture"
        );
        assert_eq!(cache.bytes, 4);
    }
}
