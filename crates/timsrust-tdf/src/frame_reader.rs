mod binary;
pub(crate) mod compression1;
pub(crate) mod compression2;
pub(crate) mod frame_info_reader;

use binary::TdfBinFileReader;
use std::{collections::HashMap, path::Path};
use timsrust_core::{
    FrameIons, io::formats::binary::BinaryReader, utils::reader::Reader,
};

pub(crate) use frame_info_reader::FrameInfoReader;

use crate::{
    TDFPathError,
    frame_reader::{
        compression1::{
            TdfBlobReaderCompression1, TdfBlobReaderErrorCompression1,
        },
        compression2::{TdfBlobReader, TdfBlobReaderError},
    },
    metadata::compression_settings,
};

pub use frame_info_reader::FrameReaderErrorInternal;

use super::{
    MetadataReaderError, QuadrupoleSettingsReaderError, TDFPathLike,
    file_readers::sql_reader::{
        ReadableSqlHashMap, SqlReader, SqlReaderError, metadata::SqlMetadata,
    },
};

/// Adapts a raw blob reader (indexed by binary file offset) to be indexed by
/// frame id, using the offset table from [`FrameInfoReader`].
#[derive(Debug)]
struct TdfOffsetIonReader<B> {
    blob_reader: B,
    offsets: HashMap<usize, usize>,
}

impl<B> TdfOffsetIonReader<B> {
    fn new(blob_reader: B, offsets: HashMap<usize, usize>) -> Self {
        Self {
            blob_reader,
            offsets,
        }
    }
}

impl<B: Reader<FrameIons>> Reader<FrameIons> for TdfOffsetIonReader<B>
where
    FrameReaderError: From<B::Error>,
{
    type Error = FrameReaderError;

    fn get(&self, index: usize) -> Result<FrameIons, Self::Error> {
        let offset = self
            .offsets
            .get(&index)
            .copied()
            .ok_or(FrameReaderError::IndexOutOfBounds)?;
        self.blob_reader.get(offset).map_err(FrameReaderError::from)
    }
}

/// Unifies the two TDF compression schemes into a single [`Reader<FrameIons>`].
#[allow(private_interfaces)]
#[derive(Debug)]
pub enum TdfIonReader {
    Compression1(TdfOffsetIonReader<TdfBlobReaderCompression1>),
    Compression2(TdfOffsetIonReader<TdfBlobReader>),
}

impl Reader<FrameIons> for TdfIonReader {
    type Error = FrameReaderError;

    fn get(&self, index: usize) -> Result<FrameIons, FrameReaderError> {
        match self {
            Self::Compression1(r) => r.get(index),
            Self::Compression2(r) => r.get(index),
        }
    }
}

/// A concrete frame reader for Bruker TDF files.
///
/// Thin newtype around
/// [`timsrust_core::FrameReader<TdfIonReader, FrameInfoReader>`].  All
/// [`FrameReader`] methods (`get_frame`, `get_info`, `iter_indices`,
/// `parallel_filter`, …) are available via [`Deref`].
#[derive(Debug)]
pub struct TdfFrameReader(
    timsrust_core::FrameReader<TdfIonReader, FrameInfoReader>,
);

impl std::ops::Deref for TdfFrameReader {
    type Target = timsrust_core::FrameReader<TdfIonReader, FrameInfoReader>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl TdfFrameReader {
    pub fn new(path: impl TDFPathLike) -> Result<Self, FrameReaderError> {
        let path = path.to_timstof_path()?;
        let sql = SqlReader::open(&path)?;
        Self::from_sql(&sql, Self::open_binary(&path)?)
    }

    /// Read frames using an exact local SQLite path and an independent binary
    /// reader. Byte zero of `binary` must be the start of `analysis.tdf_bin`.
    /// SQLite is only accessed during construction. No sibling files are required.
    pub fn from_parts(
        sqlite_path: impl AsRef<Path>,
        binary: BinaryReader,
    ) -> Result<Self, FrameReaderError> {
        Self::from_sql(&SqlReader::open_file(sqlite_path)?, binary)
    }

    fn from_sql(
        sql: &SqlReader,
        binary: BinaryReader,
    ) -> Result<Self, FrameReaderError> {
        let (compression_type, max_peaks_per_scan) =
            compression_settings(&SqlMetadata::from_sql_reader(sql)?)?;
        Self::build(
            FrameInfoReader::from_sql_reader(sql)?,
            binary,
            compression_type,
            max_peaks_per_scan,
        )
    }

    fn open_binary(
        path: &crate::TDFPath,
    ) -> Result<BinaryReader, FrameReaderError> {
        BinaryReader::from(path.tdf_bin().as_ref())
            .map_err(TdfBlobReaderError::from)
            .map_err(FrameReaderError::from)
    }

    pub fn without_metadata(
        path: impl TDFPathLike,
        compression_type: u8,
        max_peaks_per_scan: usize,
    ) -> Result<Self, FrameReaderError> {
        let path = path.to_timstof_path()?;
        Self::build(
            FrameInfoReader::new(&path)?,
            Self::open_binary(&path)?,
            compression_type,
            max_peaks_per_scan,
        )
    }

    fn build(
        mut info_reader: FrameInfoReader,
        binary: BinaryReader,
        compression_type: u8,
        max_peaks_per_scan: usize,
    ) -> Result<Self, FrameReaderError> {
        let offsets = info_reader.take_offsets();
        let file = TdfBinFileReader::new(binary, offsets.values().copied());
        let ion_reader = match compression_type {
            1 => TdfIonReader::Compression1(TdfOffsetIonReader::new(
                TdfBlobReaderCompression1::new(file, max_peaks_per_scan),
                offsets,
            )),
            2 => TdfIonReader::Compression2(TdfOffsetIonReader::new(
                TdfBlobReader::new(file),
                offsets,
            )),
            _ => {
                return Err(FrameReaderError::CompressionTypeError(
                    compression_type,
                ));
            },
        };
        Ok(Self(timsrust_core::FrameReader::new(
            ion_reader,
            info_reader,
        )))
    }

    /// Consume `self` and return the underlying generic
    /// [`timsrust_core::FrameReader`].
    pub fn into_inner(
        self,
    ) -> timsrust_core::FrameReader<TdfIonReader, FrameInfoReader> {
        self.0
    }

    /// Return the acquisition type detected from the frame metadata.
    pub fn get_acquisition(&self) -> timsrust_core::AcquisitionType {
        self.info_reader().get_acquisition()
    }
}

#[allow(private_interfaces)]
#[derive(Debug, thiserror::Error)]
pub enum FrameReaderError {
    #[error("Timscompress error")]
    TimscompressError,
    #[error("{0}")]
    TdfBlobReaderError(#[from] TdfBlobReaderError),
    #[error("{0}")]
    TdfBlobReaderErrorCompression1(#[from] TdfBlobReaderErrorCompression1),
    #[error("{0}")]
    MetadataReaderError(#[from] MetadataReaderError),
    #[error("{0}")]
    FileNotFound(String),
    #[error("{0}")]
    SqlReaderError(#[from] SqlReaderError),
    #[error("Corrupt Frame")]
    CorruptFrame,
    #[error("{0}")]
    QuadrupoleSettingsReaderError(#[from] QuadrupoleSettingsReaderError),
    #[error("Index out of bounds")]
    IndexOutOfBounds,
    #[error("Compression type {0} not understood")]
    CompressionTypeError(u8),
    #[error("Failed to read path: {0}")]
    PathError(#[from] TDFPathError),
    #[error("Got unexpected TdfBlob type")]
    UnexpectedTdfBlobError,
    #[error("{0}")]
    FrameInfoReaderError(#[from] frame_info_reader::FrameReaderErrorInternal),
    #[error("{0}")]
    CoreFrameReaderError(#[from] timsrust_core::FrameReaderError),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_from_parts() -> Result<(), Box<dyn std::error::Error>> {
        let root =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/test.d");
        let binary = BinaryReader::from(root.join("analysis.tdf_bin"))?;
        let reader =
            TdfFrameReader::from_parts(root.join("analysis.tdf"), binary)?;
        let original = TdfFrameReader::new(root.to_str().unwrap())?;
        assert_eq!(reader.len(), 4);
        for (id, peaks) in [(1, 10), (2, 26), (3, 42), (4, 58)] {
            let frame = reader.get_frame(id)?;
            assert_eq!(frame.len(), peaks);
            assert_eq!(frame, original.get_frame(id)?);
        }
        assert!(reader.get_frame(5).is_err());
        Ok(())
    }
}
