use memmap2::Mmap;
use std::ops::{Bound, Range, RangeBounds};

use crate::{Uri, cloud_store::CloudObject};

/// Errors from binary read/write operations.
#[non_exhaustive]
#[derive(Debug, thiserror::Error)]
pub enum BinaryError {
    /// An I/O error occurred.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// The requested byte range is out of bounds.
    #[error("out of bounds: {start}..{end} (len {len})")]
    OutOfBounds {
        start: usize,
        end: usize,
        len: usize,
    },
    /// Memory-mapped view is not available for this file type.
    #[error("memory-mapped view unavailable for this file type")]
    ViewUnavailable,
    /// A cloud storage error occurred.
    #[error("cloud error: {0}")]
    Cloud(#[from] crate::CloudError),
}

/// Writes raw bytes to a local file.
///
/// # Examples
///
/// ```
/// use filemanager::formats::binary::BinaryWriter;
///
/// let dir = tempfile::tempdir().unwrap();
/// let path = dir.path().join("out.bin");
/// let mut writer = BinaryWriter::new(path).unwrap();
/// writer.write(b"hello world").unwrap();
/// ```
#[derive(Debug)]
pub struct BinaryWriter {
    file: std::fs::File,
}

impl BinaryWriter {
    /// Creates a new `BinaryWriter` for the given local path.
    ///
    /// # Examples
    ///
    /// ```
    /// use filemanager::formats::binary::BinaryWriter;
    ///
    /// let dir = tempfile::tempdir().unwrap();
    /// let path = dir.path().join("data.bin");
    /// let _writer = BinaryWriter::new(path).unwrap();
    /// ```
    pub fn new(path: impl Into<Uri>) -> Result<Self, BinaryError> {
        let uri: Uri = path.into();
        let p = uri.as_path().ok_or_else(|| {
            BinaryError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Can only write to local paths",
            ))
        })?;
        let file = std::fs::File::create(p)?;
        Ok(BinaryWriter { file })
    }

    /// Writes bytes to the file.
    ///
    /// # Examples
    ///
    /// ```
    /// use filemanager::formats::binary::BinaryWriter;
    ///
    /// let dir = tempfile::tempdir().unwrap();
    /// let path = dir.path().join("data.bin");
    /// let mut writer = BinaryWriter::new(path).unwrap();
    /// writer.write(b"hello").unwrap();
    /// writer.write(b" world").unwrap();
    /// ```
    pub fn write(&mut self, data: &[u8]) -> Result<(), BinaryError> {
        use std::io::Write;
        self.file.write_all(data)?;
        Ok(())
    }

    pub fn upload(
        source: impl Into<Uri>,
        dest: impl Into<Uri>,
    ) -> Result<(), BinaryError> {
        let source_uri: Uri = source.into();
        let source_path = source_uri.as_path().ok_or_else(|| {
            BinaryError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Can only upload from local paths",
            ))
        })?;
        let dest_uri: Uri = dest.into();
        if !dest_uri.is_cloud() {
            return Err(BinaryError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Can only upload to cloud paths",
            )));
        }
        CloudObject::new(dest_uri.clone())?.upload_from(source_path)?;
        Ok(())
    }

    pub fn upload_bytes(
        bytes: Vec<u8>,
        dest: impl Into<Uri>,
    ) -> Result<(), BinaryError> {
        let dest_uri: Uri = dest.into();
        if !dest_uri.is_cloud() {
            return Err(BinaryError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Can only upload to cloud paths",
            )));
        }
        CloudObject::new(dest_uri.clone())?.upload_bytes(bytes)?;
        Ok(())
    }
}

#[derive(Debug)]
enum Inner {
    Mmap(Mmap),
    Cloud(CloudObject),
}

impl Inner {
    fn range(
        &self,
        range: std::ops::Range<usize>,
    ) -> Result<Vec<u8>, BinaryError> {
        match self {
            Inner::Mmap(m) => m
                .get(range.clone())
                .ok_or_else(|| BinaryError::OutOfBounds {
                    start: range.start,
                    end: range.end,
                    len: m.len(),
                })
                .map(|s| s.to_vec()),
            Inner::Cloud(c) => c.range(range).map_err(BinaryError::Cloud),
        }
    }

    fn view_range(
        &self,
        range: std::ops::Range<usize>,
    ) -> Result<&[u8], BinaryError> {
        match self {
            Inner::Mmap(m) => {
                m.get(range.clone())
                    .ok_or_else(|| BinaryError::OutOfBounds {
                        start: range.start,
                        end: range.end,
                        len: m.len(),
                    })
            },
            Inner::Cloud(_) => Err(BinaryError::ViewUnavailable),
        }
    }
}

impl TryFrom<&Uri> for Inner {
    type Error = BinaryError;

    fn try_from(uri: &Uri) -> Result<Self, Self::Error> {
        if uri.is_local() {
            let path = uri.as_path().ok_or_else(|| {
                BinaryError::Io(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "not a local path",
                ))
            })?;
            let file = std::fs::File::open(path)?;
            // SAFETY: `memmap2::Mmap::map` is the only way to memory-map a
            // file; the `unsafe` is imposed by the crate's API, not by any
            // unsoundness introduced here.
            let mmap = unsafe { memmap2::MmapOptions::new().map(&file) }?;
            Ok(Inner::Mmap(mmap))
        } else if uri.is_cloud() {
            let cloud_object =
                CloudObject::new(uri.clone()).map_err(BinaryError::Cloud)?;
            Ok(Inner::Cloud(cloud_object))
        } else {
            Err(BinaryError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("unsupported URI: {uri}"),
            )))
        }
    }
}

/// Reads raw bytes from a local or cloud file.
///
/// Local files are memory-mapped; cloud files support range reads.
///
/// # Examples
///
/// ```
/// use filemanager::formats::binary::{BinaryWriter, BinaryReader};
///
/// let dir = tempfile::tempdir().unwrap();
/// let path = dir.path().join("data.bin");
/// let mut writer = BinaryWriter::new(&path).unwrap();
/// writer.write(b"hello world").unwrap();
/// drop(writer);
///
/// let reader = BinaryReader::from(&path).unwrap();
/// assert_eq!(reader.read_range(..).unwrap(), b"hello world");
/// ```
#[derive(Debug)]
pub struct BinaryReader {
    inner: Inner,
    len: usize,
    offset: usize,
    original_uri: Uri,
    effective_uri: Uri,
}

impl BinaryReader {
    /// Opens a file by URI for reading.
    ///
    /// Local paths are memory-mapped. Cloud URIs (`s3://`, `az://`, `gs://`, …)
    /// are opened for range reads via the object store.
    ///
    /// # Examples
    ///
    /// ```
    /// use filemanager::formats::binary::BinaryReader;
    ///
    /// let dir = tempfile::tempdir().unwrap();
    /// let path = dir.path().join("test.bin");
    /// std::fs::write(&path, b"data").unwrap();
    /// let _reader = BinaryReader::from(&path).unwrap();
    /// ```
    pub fn from(uri: impl Into<Uri>) -> Result<Self, BinaryError> {
        let original_uri = uri.into();
        let effective_uri = original_uri.soft_cache();
        let inner = Inner::try_from(&effective_uri)?;
        let len = match &inner {
            Inner::Mmap(m) => m.len(),
            Inner::Cloud(c) => c.len().map_err(BinaryError::Cloud)?,
        };
        Ok(BinaryReader {
            inner,
            len,
            offset: 0,
            original_uri,
            effective_uri,
        })
    }

    /// Open a byte range in an existing store without authentication, caching
    /// or another HEAD request. Use `0..meta.size` for the whole object.
    /// Both URI accessors report the store-relative object key. Reads use
    /// the ETag from `meta` as a precondition when present.
    #[cfg(feature = "cloud")]
    pub fn from_object_store(
        store: std::sync::Arc<dyn object_store::ObjectStore>,
        meta: &object_store::ObjectMeta,
        bytes: Range<u64>,
    ) -> Result<Self, BinaryError> {
        let uri = Uri::from(meta.location.as_ref());
        Self {
            inner: Inner::Cloud(CloudObject::from_meta(store, meta)),
            len: usize::try_from(meta.size).map_err(std::io::Error::other)?,
            offset: 0,
            original_uri: uri.clone(),
            effective_uri: uri,
        }
        .slice(bytes)
    }

    /// Restrict this reader to a subrange. Subsequent reads and views
    /// are relative to the start of that range.
    pub fn slice(mut self, bytes: Range<u64>) -> Result<Self, BinaryError> {
        let start =
            usize::try_from(bytes.start).map_err(std::io::Error::other)?;
        let end = usize::try_from(bytes.end).map_err(std::io::Error::other)?;
        let range = self.absolute_range(start..end)?;
        self.offset = range.start;
        self.len = range.len();
        Ok(self)
    }

    fn absolute_range(
        &self,
        range: impl RangeBounds<usize>,
    ) -> Result<Range<usize>, BinaryError> {
        let after = |&value: &usize| {
            value.checked_add(1).ok_or(BinaryError::OutOfBounds {
                start: value,
                end: value,
                len: self.len,
            })
        };
        let start = match range.start_bound() {
            Bound::Included(&n) => n,
            Bound::Excluded(n) => after(n)?,
            Bound::Unbounded => 0,
        };
        let end = match range.end_bound() {
            Bound::Included(n) => after(n)?,
            Bound::Excluded(&n) => n,
            Bound::Unbounded => self.len,
        };
        if start > end || end > self.len {
            return Err(BinaryError::OutOfBounds {
                start,
                end,
                len: self.len,
            });
        }
        // Every slice is contained within its parent, whose end fits usize.
        Ok(self.offset + start..self.offset + end)
    }

    /// Returns the length of the file in bytes.
    pub fn len(&self) -> usize {
        self.len
    }

    /// Returns `true` if the file is empty.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Reads a byte range from the file.
    ///
    /// # Examples
    ///
    /// ```
    /// use filemanager::formats::binary::BinaryReader;
    ///
    /// let dir = tempfile::tempdir().unwrap();
    /// let path = dir.path().join("test.bin");
    /// std::fs::write(&path, b"hello world").unwrap();
    /// let reader = BinaryReader::from(&path).unwrap();
    /// assert_eq!(reader.read_range(0..5).unwrap(), b"hello");
    /// ```
    pub fn read_range(
        &self,
        range: impl std::ops::RangeBounds<usize>,
    ) -> Result<Vec<u8>, BinaryError> {
        let range = self.absolute_range(range)?;
        self.inner.range(range)
    }

    /// Borrows a byte range using memory-mapped access.
    ///
    /// Returns `Err(BinaryError::ViewUnavailable)` if the file is not mmap-backed.
    ///
    /// # Examples
    ///
    /// ```
    /// use filemanager::formats::binary::BinaryReader;
    ///
    /// let dir = tempfile::tempdir().unwrap();
    /// let path = dir.path().join("test.bin");
    /// std::fs::write(&path, b"hello world").unwrap();
    /// let reader = BinaryReader::from(&path).unwrap();
    /// assert_eq!(reader.view_range(6..11).unwrap(), b"world");
    /// ```
    pub fn view_range(
        &self,
        range: impl std::ops::RangeBounds<usize>,
    ) -> Result<&[u8], BinaryError> {
        let range = self.absolute_range(range)?;
        self.inner.view_range(range)
    }

    pub fn original_uri(&self) -> &Uri {
        &self.original_uri
    }

    pub fn effective_uri(&self) -> &Uri {
        &self.effective_uri
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_mmap() -> Result<(), BinaryError> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("file");
        std::fs::write(&path, b"abc123xyz")?;
        let reader = BinaryReader::from(path)?.slice(2..7)?.slice(1..4)?;
        assert_eq!(reader.len(), 3);
        assert_eq!(reader.view_range(..)?, b"123");
        assert_eq!(reader.read_range(1..=2)?, b"23");
        assert!(reader.view_range(3..4).is_err());
        assert!(reader.read_range(..=usize::MAX).is_err());
        assert!(reader.slice(0..4).is_err());
        Ok(())
    }

    #[cfg(feature = "cloud")]
    #[test]
    fn bounded_object() -> Result<(), Box<dyn std::error::Error>> {
        use object_store::{ObjectStoreExt, memory::InMemory};
        let store = std::sync::Arc::new(InMemory::new());
        let key = "test.bin".into();
        crate::runtime::block_on(store.put(&key, "abc123xyz".into()))?;
        let meta = crate::runtime::block_on(store.head(&key))?;
        let reader =
            BinaryReader::from_object_store(store.clone(), &meta, 3..6)?;
        assert_eq!(reader.read_range(..)?, b"123");
        assert_eq!(reader.read_range(1..)?, b"23");
        assert!(reader.read_range(3..)?.is_empty());
        assert!(reader.read_range(0..4).is_err());
        assert!(
            BinaryReader::from_object_store(store.clone(), &meta, 1..10)
                .is_err()
        );
        crate::runtime::block_on(store.put(&key, "replaced!".into()))?;
        assert!(reader.read_range(..).is_err());
        Ok(())
    }
}
