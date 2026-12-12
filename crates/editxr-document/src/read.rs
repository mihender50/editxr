//! Borrowed canonical bytes, as selected by ADR-034.

use std::{fmt, iter::FusedIterator, ops::Range};

use crate::DocumentRope;

/// An offset beyond the end of the BOM-free canonical source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceOffsetError {
    /// Rejected byte offset.
    pub offset: usize,
    /// Length of the canonical source in bytes, excluding any BOM.
    pub len_bytes: usize,
}

impl fmt::Display for SourceOffsetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "source offset {} exceeds byte length {}",
            self.offset, self.len_bytes
        )
    }
}

impl std::error::Error for SourceOffsetError {}

/// An inverted or out-of-bounds range in the BOM-free canonical source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceRangeError {
    /// Rejected inclusive start byte offset.
    pub start: usize,
    /// Rejected exclusive end byte offset.
    pub end: usize,
    /// Length of the canonical source in bytes, excluding any BOM.
    pub len_bytes: usize,
}

impl fmt::Display for SourceRangeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "invalid source range {}..{} for byte length {}",
            self.start, self.end, self.len_bytes
        )
    }
}

impl std::error::Error for SourceRangeError {}

impl DocumentRope {
    /// Borrows the storage chunk suffix beginning exactly at `offset`.
    ///
    /// Offsets count canonical UTF-8 bytes, excluding the file's optional BOM.
    /// Any byte offset is valid, including the interior of a UTF-8 character.
    /// The returned bytes therefore need not be valid UTF-8 on their own.
    /// Before EOF the slice is nonempty; at EOF it is empty. Chunk boundaries
    /// are storage details and may differ after edits.
    ///
    /// This read performs no allocation or text copy and takes O(log N) time.
    /// The immutable borrow prevents replacing or mutating its backing source
    /// while the returned bytes are still in use.
    ///
    /// # Errors
    /// Returns [`SourceOffsetError`] when `offset > self.len_bytes()`.
    pub fn bytes_at(&self, offset: usize) -> Result<&[u8], SourceOffsetError> {
        let len_bytes = self.len_bytes();
        if offset > len_bytes {
            return Err(SourceOffsetError { offset, len_bytes });
        }
        if offset == len_bytes {
            return Ok(&[]);
        }
        let (chunk, start, _, _) = self.rope.chunk_at_byte(offset);
        // Slice BYTES, never str: callback offsets may be inside a scalar.
        Ok(&chunk.as_bytes()[offset - start..])
    }

    /// Borrows exactly the canonical byte range `[range.start, range.end)`.
    ///
    /// Both endpoints may be inside UTF-8 characters. An empty valid range
    /// yields no items. Every yielded slice is nonempty and borrowed directly
    /// from the immutable source. The BOM is excluded and CR/LF bytes are not
    /// normalized. Consumers needing text must validate UTF-8 explicitly.
    ///
    /// Construction takes O(1) time. Traversal seeks each storage chunk in
    /// O(log N) time, with constant iterator state and no allocation or copy.
    /// This deliberately avoids the allocating vendor chunk-iterator stack.
    /// It does not establish the transaction-plus-parse performance budget.
    ///
    /// # Errors
    /// Returns [`SourceRangeError`] unless `start <= end <= self.len_bytes()`.
    pub fn byte_chunks(
        &self,
        range: Range<usize>,
    ) -> Result<DocumentByteChunks<'_>, SourceRangeError> {
        let len_bytes = self.len_bytes();
        if range.start > range.end || range.end > len_bytes {
            return Err(SourceRangeError {
                start: range.start,
                end: range.end,
                len_bytes,
            });
        }
        Ok(DocumentByteChunks {
            source: self,
            next: range.start,
            end: range.end,
        })
    }
}

/// An allocation-free traversal of a validated canonical byte range.
///
/// Construct with [`DocumentRope::byte_chunks`]. Slices have the source's
/// lifetime, so a caller may retain a slice after advancing this iterator.
/// Storage types and mutable access are private to `editxr-document`.
pub struct DocumentByteChunks<'a> {
    source: &'a DocumentRope,
    next: usize,
    end: usize,
}

impl fmt::Debug for DocumentByteChunks<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Diagnostics expose the remaining range, never document contents.
        f.debug_struct("DocumentByteChunks")
            .field("next", &self.next)
            .field("end", &self.end)
            .finish_non_exhaustive()
    }
}

impl<'a> Iterator for DocumentByteChunks<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<Self::Item> {
        if self.next == self.end {
            return None;
        }
        // Construction validated the range. Immutable source and bounded
        // progress preserve next < end <= source.len_bytes().
        let bytes = self
            .source
            .bytes_at(self.next)
            .expect("validated immutable source range");
        let take = bytes.len().min(self.end - self.next);
        self.next += take;
        Some(&bytes[..take])
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let remaining = self.end - self.next;
        (usize::from(remaining != 0), Some(remaining))
    }
}

impl FusedIterator for DocumentByteChunks<'_> {}
