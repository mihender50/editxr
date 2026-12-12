//! Which images are on the screen, where, and what the protocol owes them.
//!
//! The screen is the authority here, not the document. A block that scrolled
//! out of the viewport still exists in the document, and a Kitty placement is
//! painted by the terminal rather than by the cell model, so nothing in a frame
//! can erase or move one. Each frame states what it wants placed; this compares
//! that with what is already there; the difference is the protocol work.
//!
//! # Three separations that round 1 did not make
//!
//! **An image is not a placement.** One file shown in two blocks is one
//! transmission and two placements, identified by the pair `(image id,
//! placement id)`. Round 1 keyed the live set by path, so the second block
//! silently replaced the first's entry, transmitted nothing, and rendered as
//! blank cells (REVIEW-230 R3).
//!
//! **A placement belongs to a BLOCK, not to a file.** The key is the source
//! line the block starts on, which survives scrolling and tells two blocks
//! apart when they name the same file.
//!
//! **A moved rectangle is not an unchanged placement.** editxr repaints cells;
//! it never scrolls the terminal. So when a block moves up the screen its cells
//! move and the picture does not: it stays over whatever text is now there, and
//! the block's new cells stay blank. A moved rect is therefore a delete plus a
//! re-placement, not a remembered number (REVIEW-230 R2).
//!
//! The capability that gates all of this lives in [`crate::graphics_reply`],
//! because a terminal's answer arrives as keystrokes rather than as bytes
//! (editxr #229).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// The identity a transmitted image is valid for.
///
/// The same `(len, mtime)` pair S1's header cache uses, so a file replaced in
/// place invalidates the cached pixel size and the transmitted bytes together
/// rather than one of the two.
pub type ImageIdentity = (u64, SystemTime);

/// Which block a placement belongs to: the source line it starts on.
///
/// Not the path -- two blocks may name the same file, and a path cannot tell
/// them apart. Not the screen row either, which changes on every scroll.
pub type BlockKey = usize;

/// A rectangle of cells: `(row, col, cols, rows)`, in screen coordinates.
pub type Rect = (u16, u16, u16, u16);

/// An image the terminal currently holds.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LiveImage {
    id: u32,
    identity: ImageIdentity,
}

/// A placement the terminal is currently painting.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LivePlacement {
    image_id: u32,
    placement_id: u32,
    path: PathBuf,
    rect: Rect,
}

/// What a frame wants placed, before it is compared with what is on screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesiredPlacement {
    /// The source line the block starts on.
    pub block: BlockKey,
    /// The resolved path, which is also the image key.
    pub path: PathBuf,
    /// What the file is now.
    pub identity: ImageIdentity,
    /// Where the block is on screen, and how big.
    pub rect: Rect,
}

/// One image to send and place.
///
/// A struct rather than a tuple because it carries five things, one of which
/// (`block`) exists only so the emitter can tell this set to forget a block
/// whose file disappeared between the stat and the read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transmission {
    /// The image id the bytes will be stored under.
    pub image_id: u32,
    /// The placement id this block's picture will be identified by.
    pub placement_id: u32,
    /// Where it goes, and how big.
    pub rect: Rect,
    /// The file to read.
    pub path: PathBuf,
    /// Identity observed before the read request was admitted.
    pub identity: ImageIdentity,
    /// The block that wanted it.
    pub block: BlockKey,
}

/// One frame's worth of protocol work, in the order it must be emitted.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct PlacementDelta {
    /// `(image id, placement id)` -- the placement goes, the image data stays,
    /// because a block that scrolled off may well scroll back.
    pub delete_placements: Vec<(u32, u32)>,
    /// Image ids whose DATA is freed as well (`d=I`).
    ///
    /// hq's ruling of REVIEW-230-R2: only two things free data -- a file whose
    /// identity changed, because that picture will never be asked for again, and
    /// leaving the alternate screen. A scroll-out keeps the bytes (`d=i`) and
    /// re-places with `a=p` when the block comes back, and an invalidation
    /// (resize, SIGCONT) does the same. Round 2 freed data on scroll-out too,
    /// which contradicted both this doc comment and F-055-UBI-04's "transmit
    /// once per (path, length, mtime)": scrolling a block off and back on
    /// re-sent the whole file.
    pub delete_images: Vec<u32>,
    /// Send the bytes and place them.
    pub transmit: Vec<Transmission>,
    /// `(image id, placement id, rect)` -- the terminal already has the bytes.
    pub place: Vec<(u32, u32, Rect)>,
}

impl PlacementDelta {
    /// Whether this frame owes the terminal nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.delete_placements.is_empty()
            && self.delete_images.is_empty()
            && self.transmit.is_empty()
            && self.place.is_empty()
    }
}

/// The images and placements on the screen right now.
#[derive(Debug, Default)]
pub struct PlacementSet {
    images: HashMap<PathBuf, LiveImage>,
    placements: HashMap<BlockKey, LivePlacement>,
    next_image_id: u32,
    next_placement_id: u32,
}

/// Whether a clear should free the terminal's copy of each image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FreeData {
    /// Keep the bytes; the next frame re-places them with `a=p`.
    No,
    /// Free the bytes as well (`d=I`).
    Yes,
}

/// Hand out the next id. Ids start at 1 and wrap to 1: the protocol reserves
/// zero for both the image id and the placement id.
///
/// Wrapping rather than saturating: `saturating_add` at `u32::MAX` would hand
/// out the same id forever, and a repeated id lets a delete for the old thing
/// remove the new one. Wrapping repeats an id only after 4.29 billion of them
/// in one session, by which time the first is long gone.
fn next_id(counter: &mut u32) -> u32 {
    let id = *counter;
    *counter = if *counter == u32::MAX {
        1
    } else {
        *counter + 1
    };
    id
}

impl PlacementSet {
    /// A set with nothing on screen.
    #[must_use]
    pub fn new() -> Self {
        Self {
            images: HashMap::new(),
            placements: HashMap::new(),
            next_image_id: 1,
            next_placement_id: 1,
        }
    }

    /// How many placements are on the screen.
    #[must_use]
    pub fn len(&self) -> usize {
        self.placements.len()
    }

    /// Whether nothing is placed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.placements.is_empty()
    }

    /// How many distinct images the terminal is holding for us.
    #[must_use]
    pub fn image_count(&self) -> usize {
        self.images.len()
    }

    /// The image id a path currently holds, if it has been transmitted.
    #[must_use]
    pub fn image_id_of(&self, path: &Path) -> Option<u32> {
        self.images.get(path).map(|image| image.id)
    }

    /// Whether an asynchronous read still names this exact cached image.
    #[must_use]
    pub fn image_matches(&self, path: &Path, identity: ImageIdentity, image_id: u32) -> bool {
        self.images
            .get(path)
            .is_some_and(|image| image.id == image_id && image.identity == identity)
    }

    /// Current placements that still request one exact image, in block order.
    #[must_use]
    pub fn placements_for_image(
        &self,
        path: &Path,
        identity: ImageIdentity,
        image_id: u32,
        desired: &[DesiredPlacement],
    ) -> Vec<(BlockKey, u32, Rect)> {
        if !self.image_matches(path, identity, image_id) {
            return Vec::new();
        }
        let mut current = self
            .placements
            .iter()
            .filter_map(|(block, live)| {
                let still_wanted = desired.iter().any(|want| {
                    want.block == *block
                        && want.path == path
                        && want.identity == identity
                        && want.rect == live.rect
                });
                (live.image_id == image_id && live.path == path && still_wanted).then_some((
                    *block,
                    live.placement_id,
                    live.rect,
                ))
            })
            .collect::<Vec<_>>();
        current.sort_by_key(|(block, _, _)| *block);
        current
    }

    /// Forget image data that never reached the terminal, and its dependent
    /// placements, so a later visible frame can request a fresh transmission.
    pub fn forget_image(&mut self, image_id: u32) {
        let path = self
            .images
            .iter()
            .find_map(|(path, image)| (image.id == image_id).then(|| path.clone()));
        if let Some(path) = path {
            self.images.remove(&path);
        }
        self.placements
            .retain(|_, placement| placement.image_id != image_id);
    }

    /// The placement a block currently holds, as `(image id, placement id)`.
    #[must_use]
    pub fn placement_of(&self, block: BlockKey) -> Option<(u32, u32)> {
        self.placements
            .get(&block)
            .map(|placement| (placement.image_id, placement.placement_id))
    }

    /// Reconcile the screen with what this frame wants, and report the work.
    pub fn reconcile(&mut self, desired: &[DesiredPlacement]) -> PlacementDelta {
        let mut delta = PlacementDelta::default();

        // 1. Placements that must go: the block is gone, or it now wants a
        //    different file, or a different identity of the same file, or the
        //    same picture at a DIFFERENT RECTANGLE. The last is the one round 1
        //    missed -- the terminal does not move a placement when the cells
        //    under it are repainted somewhere else.
        let mut doomed: Vec<BlockKey> = Vec::new();
        for (block, live) in &self.placements {
            let keep = desired
                .iter()
                .find(|want| want.block == *block)
                .is_some_and(|want| {
                    want.path == live.path
                        && want.rect == live.rect
                        && self
                            .images
                            .get(&live.path)
                            .is_some_and(|image| image.identity == want.identity)
                });
            if !keep {
                delta
                    .delete_placements
                    .push((live.image_id, live.placement_id));
                doomed.push(*block);
            }
        }
        delta.delete_placements.sort_unstable();
        for block in doomed {
            self.placements.remove(&block);
        }

        // 2. Images whose bytes are no longer VALID. An image nobody is
        //    showing right now is left alone: the block may scroll straight back,
        //    and re-sending the file for that would break UBI-04's "transmit once
        //    per (path, length, mtime)". Only a changed identity frees data here;
        //    leaving the screen is `clear(FreeData::Yes)`.
        let mut stale: Vec<PathBuf> = Vec::new();
        for (path, image) in &self.images {
            let changed = desired
                .iter()
                .any(|want| want.path == *path && want.identity != image.identity);
            if changed {
                delta.delete_images.push(image.id);
                stale.push(path.clone());
            }
        }
        delta.delete_images.sort_unstable();
        for path in stale {
            self.images.remove(&path);
        }

        // 3. What this frame wants, in block order so the emitted bytes do not
        //    depend on hash iteration order.
        let mut wanted: Vec<&DesiredPlacement> = desired.iter().collect();
        wanted.sort_by_key(|want| want.block);
        for want in wanted {
            if self.placements.contains_key(&want.block) {
                continue; // survived step 1 unchanged: nothing to say
            }
            let (image_id, already_held) = if let Some(image) = self.images.get(&want.path) {
                (image.id, true)
            } else {
                let id = next_id(&mut self.next_image_id);
                self.images.insert(
                    want.path.clone(),
                    LiveImage {
                        id,
                        identity: want.identity,
                    },
                );
                (id, false)
            };
            let placement_id = next_id(&mut self.next_placement_id);
            self.placements.insert(
                want.block,
                LivePlacement {
                    image_id,
                    placement_id,
                    path: want.path.clone(),
                    rect: want.rect,
                },
            );
            if already_held {
                delta.place.push((image_id, placement_id, want.rect));
            } else {
                delta.transmit.push(Transmission {
                    image_id,
                    placement_id,
                    rect: want.rect,
                    path: want.path.clone(),
                    identity: want.identity,
                    block: want.block,
                });
            }
        }

        delta
    }

    /// Forget one block's placement, without emitting anything.
    ///
    /// For the one case the protocol cannot help with: the file vanished
    /// between the stat that decided to place it and the read that would have
    /// sent it. Nothing was transmitted, so there is nothing to delete -- but
    /// the set must stop believing the block is placed, or every later frame
    /// sees an unchanged placement, says nothing, and the block stays blank.
    pub fn forget(&mut self, block: BlockKey) {
        let Some(gone) = self.placements.remove(&block) else {
            return;
        };
        // The image entry was recorded BEFORE the bytes were read, so it now
        // describes an image the terminal never received. Leaving it means the
        // next frame with the same `(len, mtime)` sends `a=p` for an id that
        // does not exist -- and with `q=2` on a transmission the error is
        // suppressed, so the block would stay blank with no placeholder and
        // nothing in the stream to say why (REVIEW-230-R2 RR2).
        //
        // Every other placement of the same image goes too: in a frame where two
        // blocks share the file, only the first carries the transmission, so the
        // second's `a=p` is just as phantom.
        self.images.remove(&gone.path);
        self.placements
            .retain(|_, live| live.image_id != gone.image_id);
    }

    /// Drop every placement, and the image data too if asked.
    ///
    /// Two callers, two answers, per hq's ruling. An invalidation -- a resize or
    /// a resume from SIGCONT -- drops the placements only ([`FreeData::No`]):
    /// the screen is no longer ours to reason about, but the terminal still
    /// holds the pictures and the next frame re-places them with `a=p`. Leaving
    /// the alternate screen drops the data as well ([`FreeData::Yes`]), because
    /// nothing will ask for it again and a picture stranded over the shell
    /// prompt is the thing to avoid.
    pub fn clear(&mut self, free_data: FreeData) -> PlacementDelta {
        let mut delta = PlacementDelta::default();
        for live in self.placements.values() {
            delta
                .delete_placements
                .push((live.image_id, live.placement_id));
        }
        self.placements.clear();
        if free_data == FreeData::Yes {
            for image in self.images.values() {
                delta.delete_images.push(image.id);
            }
            self.images.clear();
        }
        delta.delete_placements.sort_unstable();
        delta.delete_images.sort_unstable();
        delta
    }
}

#[cfg(test)]
mod tests {
    use super::{DesiredPlacement, PlacementDelta, PlacementSet, Rect};
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime};

    fn want(block: usize, path: &str, len: u64, rect: Rect) -> DesiredPlacement {
        DesiredPlacement {
            block,
            path: PathBuf::from(path),
            identity: (len, SystemTime::UNIX_EPOCH + Duration::from_secs(1)),
            rect,
        }
    }

    // traceability: F-055-UBI-04 - a visible block is transmitted once
    #[test]
    fn a_newly_visible_block_is_transmitted_once_and_not_again() {
        let mut set = PlacementSet::new();
        let first = set.reconcile(&[want(1, "a.png", 10, (2, 0, 20, 6))]);
        assert_eq!(first.transmit.len(), 1, "a new block transmits");
        assert_eq!(first.transmit[0].rect, (2, 0, 20, 6), "with its rectangle");
        assert!(first.place.is_empty() && first.delete_placements.is_empty());

        let again = set.reconcile(&[want(1, "a.png", 10, (2, 0, 20, 6))]);
        assert_eq!(
            again,
            PlacementDelta::default(),
            "an unchanged visible block costs no protocol bytes on later frames; \
             re-sending every frame would be the image flickering ten times a second"
        );
    }

    // traceability: F-055-EVT-11 - a block that leaves the viewport is deleted
    #[test]
    fn a_block_that_scrolls_out_of_the_viewport_is_deleted() {
        let mut set = PlacementSet::new();
        let placed = set.reconcile(&[want(1, "a.png", 10, (2, 0, 20, 6))]);
        let (image_id, placement_id) =
            (placed.transmit[0].image_id, placed.transmit[0].placement_id);

        let gone = set.reconcile(&[]);
        assert_eq!(
            gone.delete_placements,
            vec![(image_id, placement_id)],
            "the placement must be deleted by (image id, placement id)"
        );
        assert_eq!(
            gone.delete_images,
            [] as [u32; 0],
            "but NOT the image data: the block may scroll straight back, and \
             re-sending the file for that would break UBI-04's transmit-once"
        );
        assert!(set.is_empty(), "the placement is forgotten");
        assert_eq!(set.image_count(), 1, "the image is not");

        let back = set.reconcile(&[want(1, "a.png", 10, (2, 0, 20, 6))]);
        assert_eq!(
            back.transmit,
            [] as [crate::image_display::Transmission; 0],
            "coming back costs no transmission..."
        );
        assert_eq!(back.place.len(), 1, "...only a re-placement");
    }

    // traceability: F-055-EVT-11 - a block that MOVES is re-placed (R2)
    #[test]
    fn a_block_that_moves_while_staying_visible_is_deleted_and_re_placed() {
        // editxr repaints cells and never scrolls the terminal, so a picture
        // does not follow its block up the screen. Remembering the new rect and
        // emitting nothing -- which is what round 1 did -- leaves the image over
        // whatever text is now there, and the block's new cells blank.
        let mut set = PlacementSet::new();
        let placed = set.reconcile(&[want(1, "a.png", 10, (5, 0, 20, 6))]);
        let (image_id, first_placement) =
            (placed.transmit[0].image_id, placed.transmit[0].placement_id);

        let moved = set.reconcile(&[want(1, "a.png", 10, (2, 0, 20, 6))]);
        assert_eq!(
            moved.delete_placements,
            vec![(image_id, first_placement)],
            "the placement at the old rectangle must be deleted"
        );
        assert_eq!(
            moved.delete_images,
            [] as [u32; 0],
            "but the image DATA stays: the same picture is about to be shown again"
        );
        assert_eq!(
            moved.transmit,
            [] as [crate::image_display::Transmission; 0],
            "and the bytes are not re-sent"
        );
        assert_eq!(
            moved.place.len(),
            1,
            "it is re-placed from the copy the terminal already holds"
        );
        assert_eq!(moved.place[0].0, image_id, "same image");
        assert_eq!(moved.place[0].2, (2, 0, 20, 6), "at the new rectangle");
        assert_ne!(
            moved.place[0].1, first_placement,
            "under a new placement id, so a delete already in flight for the old \
             one cannot remove the new"
        );
    }

    // traceability: F-055-UBI-04 - one image, two blocks (R3)
    #[test]
    fn the_same_image_in_two_blocks_is_transmitted_once_and_placed_twice() {
        // Round 1 keyed the live set by PATH, so the second block overwrote the
        // first's entry, transmitted nothing, and showed blank cells.
        let mut set = PlacementSet::new();
        let delta = set.reconcile(&[
            want(1, "a.png", 10, (2, 0, 20, 6)),
            want(9, "a.png", 10, (12, 0, 20, 6)),
        ]);

        assert_eq!(delta.transmit.len(), 1, "the bytes cross the tty once");
        assert_eq!(delta.place.len(), 1, "and the second block is a placement");
        assert_eq!(set.image_count(), 1, "one image");
        assert_eq!(set.len(), 2, "two placements");

        let first_block = delta.transmit[0].clone();
        let (image_id, first_placement, first_rect) = (
            first_block.image_id,
            first_block.placement_id,
            first_block.rect,
        );
        let (second_image, second_placement, second_rect) = delta.place[0];
        assert_eq!(second_image, image_id, "both placements share the image id");
        assert_ne!(
            second_placement, first_placement,
            "and differ in the placement id, which is what tells them apart"
        );
        assert_eq!(first_rect, (2, 0, 20, 6));
        assert_eq!(second_rect, (12, 0, 20, 6));
    }

    // traceability: F-055-EVT-11 - deleting one of two shared placements
    #[test]
    fn scrolling_one_of_two_blocks_out_deletes_only_its_placement() {
        let mut set = PlacementSet::new();
        let delta = set.reconcile(&[
            want(1, "a.png", 10, (2, 0, 20, 6)),
            want(9, "a.png", 10, (12, 0, 20, 6)),
        ]);
        let kept = set.placement_of(1).expect("block 1 is placed");
        let going = set.placement_of(9).expect("block 9 is placed");
        assert_eq!(delta.transmit.len(), 1);

        let after = set.reconcile(&[want(1, "a.png", 10, (2, 0, 20, 6))]);
        assert_eq!(
            after.delete_placements,
            vec![going],
            "only the placement of the block that left"
        );
        assert_eq!(
            after.delete_images,
            [] as [u32; 0],
            "the image is still in use by the block that stayed"
        );
        assert_eq!(
            set.placement_of(1),
            Some(kept),
            "and the surviving block keeps its placement untouched"
        );
    }

    // traceability: F-055-EVT-11 - a changed source frees the old image
    #[test]
    fn a_file_replaced_in_place_deletes_the_image_data_and_re_transmits() {
        let mut set = PlacementSet::new();
        let placed = set.reconcile(&[want(1, "a.png", 10, (2, 0, 20, 6))]);
        let old_image = placed.transmit[0].image_id;

        let changed = set.reconcile(&[want(1, "a.png", 999, (2, 0, 20, 6))]);
        assert_eq!(
            changed.delete_images,
            vec![old_image],
            "the stale bytes are freed, not merely unreferenced: nothing will ask \
             for that picture again"
        );
        assert_eq!(changed.transmit.len(), 1, "and the new bytes are sent");
        assert_ne!(
            changed.transmit[0].image_id, old_image,
            "under a new image id"
        );
    }

    // traceability: F-055-EVT-11 - invalidation clears images and placements
    #[test]
    fn clear_deletes_every_placement_and_every_image() {
        let mut set = PlacementSet::new();
        set.reconcile(&[
            want(1, "a.png", 10, (2, 0, 20, 6)),
            want(9, "b.png", 11, (12, 0, 10, 4)),
        ]);
        let invalidated = set.clear(super::FreeData::No);
        assert_eq!(invalidated.delete_placements.len(), 2, "both placements");
        assert_eq!(
            invalidated.delete_images,
            [] as [u32; 0],
            "an invalidation keeps the terminal's copies: it is the SCREEN that \
             is no longer ours to reason about, not the image store"
        );
        assert!(set.is_empty(), "no placements");
        assert_eq!(set.image_count(), 2, "both images still held");

        let after = set.reconcile(&[want(1, "a.png", 10, (2, 0, 20, 6))]);
        assert_eq!(
            after.transmit,
            [] as [crate::image_display::Transmission; 0],
            "so nothing is re-sent..."
        );
        assert_eq!(after.place.len(), 1, "...it is re-placed");

        let leaving = set.clear(super::FreeData::Yes);
        assert_eq!(
            leaving.delete_images.len(),
            2,
            "leaving the alternate screen frees every image: nothing will ask \
             for them again"
        );
        assert_eq!(set.image_count(), 0);
    }

    // traceability: F-055-UNW-03 - a vanished file leaves no phantom image
    #[test]
    fn forgetting_a_block_whose_file_vanished_drops_the_image_too() {
        // The image entry is recorded BEFORE the bytes are read, so after a
        // failed read it describes an image the terminal never received. Round 2
        // dropped only the placement, so the next frame with the same identity
        // sent `a=p` for an id that does not exist -- and `q=2` hid the error.
        let mut set = PlacementSet::new();
        let placed = set.reconcile(&[
            want(1, "a.png", 10, (2, 0, 20, 6)),
            want(9, "a.png", 10, (12, 0, 20, 6)),
        ]);
        assert_eq!(placed.transmit.len(), 1);
        assert_eq!(placed.place.len(), 1, "two blocks share one image");

        // The read of the transmitting block failed.
        set.forget(placed.transmit[0].block);
        assert_eq!(
            set.image_count(),
            0,
            "the image the terminal never received must go with it"
        );
        assert!(
            set.is_empty(),
            "and so must the OTHER block's placement, which is just as phantom: \
             only the first block carried the transmission"
        );

        // Same file, same identity, next frame.
        let again = set.reconcile(&[want(1, "a.png", 10, (2, 0, 20, 6))]);
        assert_eq!(
            again.transmit.len(),
            1,
            "it must be TRANSMITTED again, not placed: the terminal has nothing \
             under that id"
        );
        assert_eq!(again.place, [] as [(u32, u32, Rect); 0]);
    }

    // traceability: F-055-UBI-04 - ids are usable as delete targets
    #[test]
    fn ids_are_never_zero_and_are_not_reused_while_a_placement_lives() {
        let mut set = PlacementSet::new();
        let first = set.reconcile(&[want(1, "a.png", 10, (2, 0, 20, 6))]);
        let (image_a, placement_a) = (first.transmit[0].image_id, first.transmit[0].placement_id);
        set.reconcile(&[]);
        // The image survives the scroll-out now, so coming back is a PLACEMENT.
        let second = set.reconcile(&[want(1, "a.png", 10, (2, 0, 20, 6))]);
        assert_eq!(
            second.transmit,
            [] as [crate::image_display::Transmission; 0],
            "the file is not re-sent for a scroll-out and back"
        );
        let (image_b, placement_b) = (second.place[0].0, second.place[0].1);

        assert_ne!(image_a, 0, "the protocol reserves zero for the image id");
        assert_ne!(placement_a, 0, "and for the placement id");
        assert_ne!(
            placement_a, placement_b,
            "a reused placement id would let a stale delete remove the new one"
        );
        assert_eq!(
            image_a, image_b,
            "the image id is the SAME, though: it is the same bytes in the \
             terminal, and that is the point of keeping them"
        );
    }
}
