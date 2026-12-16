use std::borrow::Cow;
use timsrust_core::FrameIons;
use timsrust_core::io::formats::binary::BinaryError;
use timsrust_core::utils::reader::Reader;
use zstd::decode_all;

use super::binary::{HEADER_BYTES, TdfBinFileReader};

const BLOB_TYPE_SIZE: usize = std::mem::size_of::<u32>();

#[derive(Debug)]
pub(crate) struct TdfBlobReader {
    bin_file_reader: TdfBinFileReader,
}

impl TdfBlobReader {
    pub(super) fn new(bin_file_reader: TdfBinFileReader) -> Self {
        Self { bin_file_reader }
    }

    fn read_blob_at_offset(
        &self,
        offset: usize,
    ) -> Result<TdfBlob, TdfBlobReaderError> {
        let frame = self.bin_file_reader.frame(offset)?;
        let data = &frame[HEADER_BYTES..];
        if data.is_empty() {
            return Err(TdfBlobReaderError::EmptyData);
        }
        let bytes =
            decode_all(data).map_err(|_| TdfBlobReaderError::Decompression)?;
        Ok(TdfBlob::new(Cow::Owned(bytes))?)
    }
}

#[allow(private_interfaces)]
#[derive(Debug, thiserror::Error)]
pub(crate) enum TdfBlobReaderError {
    #[error("{0}")]
    TdfBlob(#[from] TdfBlobError),
    #[error("No binary data")]
    EmptyData,
    #[error("Decompression fails")]
    Decompression,
    #[error("{0}")]
    FileError(#[from] BinaryError),
    #[error("Corrupt frame data")]
    CorruptFrame,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct TdfBlob {
    bytes: Vec<u8>,
}

impl TdfBlob {
    fn concatenate_bytes(b1: u8, b2: u8, b3: u8, b4: u8) -> u32 {
        b1 as u32
            | ((b2 as u32) << 8)
            | ((b3 as u32) << 16)
            | ((b4 as u32) << 24)
    }

    fn len(&self) -> usize {
        self.bytes.len() / BLOB_TYPE_SIZE
    }

    fn new(bytes: std::borrow::Cow<[u8]>) -> Result<Self, TdfBlobError> {
        if !bytes.len().is_multiple_of(BLOB_TYPE_SIZE) {
            Err(TdfBlobError(bytes.len()))
        } else {
            Ok(Self {
                bytes: bytes.into_owned(),
            })
        }
    }

    fn get(&self, index: usize) -> Option<u32> {
        if index >= self.len() {
            None
        } else {
            Some(Self::concatenate_bytes(
                self.bytes[index],
                self.bytes[index + self.len()],
                self.bytes[index + 2 * self.len()],
                self.bytes[index + 3 * self.len()],
            ))
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("Length {0} is not a multiple of {BLOB_TYPE_SIZE}")]
struct TdfBlobError(usize);

impl Reader<FrameIons> for TdfBlobReader {
    type Error = TdfBlobReaderError;

    fn get(&self, index: usize) -> Result<FrameIons, Self::Error> {
        let blob = self.read_blob_at_offset(index)?;
        let scan_count =
            blob.get(0).ok_or(TdfBlobReaderError::CorruptFrame)? as usize;
        if scan_count == 0 || scan_count > blob.len() {
            return Err(TdfBlobReaderError::CorruptFrame);
        }
        let peak_count: usize = (blob.len() - scan_count) / 2;
        let scan_offsets = read_scan_offsets(scan_count, peak_count, &blob)?;
        let intensities = read_intensities(scan_count, peak_count, &blob)?;
        let tof_indices =
            read_tof_indices(scan_count, peak_count, &blob, &scan_offsets)?;
        let frame_ions = FrameIons::new(
            scan_offsets,
            tof_indices.iter().map(|&x| x.try_into().unwrap()).collect(),
            intensities.iter().map(|&x| x.try_into().unwrap()).collect(),
        );
        Ok(frame_ions)
    }
}

fn read_scan_offsets(
    scan_count: usize,
    peak_count: usize,
    blob: &TdfBlob,
) -> Result<Vec<usize>, TdfBlobReaderError> {
    let mut scan_offsets: Vec<usize> = Vec::with_capacity(scan_count + 1);
    scan_offsets.push(0);
    for scan_index in 0..scan_count - 1 {
        let index = scan_index + 1;
        let scan_size: usize =
            (blob.get(index).ok_or(TdfBlobReaderError::CorruptFrame)? / 2)
                as usize;
        scan_offsets.push(scan_offsets[scan_index] + scan_size);
    }
    scan_offsets.push(peak_count);
    Ok(scan_offsets)
}

fn read_intensities(
    scan_count: usize,
    peak_count: usize,
    blob: &TdfBlob,
) -> Result<Vec<u32>, TdfBlobReaderError> {
    let mut intensities: Vec<u32> = Vec::with_capacity(peak_count);
    for peak_index in 0..peak_count {
        let index: usize = scan_count + 1 + 2 * peak_index;
        intensities
            .push(blob.get(index).ok_or(TdfBlobReaderError::CorruptFrame)?);
    }
    Ok(intensities)
}

fn read_tof_indices(
    scan_count: usize,
    peak_count: usize,
    blob: &TdfBlob,
    scan_offsets: &[usize],
) -> Result<Vec<u32>, TdfBlobReaderError> {
    let mut tof_indices: Vec<u32> = Vec::with_capacity(peak_count);
    for scan_index in 0..scan_count {
        let start_offset: usize = scan_offsets[scan_index];
        let end_offset: usize = scan_offsets[scan_index + 1];
        let mut current_sum: u32 = 0;
        for peak_index in start_offset..end_offset {
            let index = scan_count + 2 * peak_index;
            let tof_index: u32 =
                blob.get(index).ok_or(TdfBlobReaderError::CorruptFrame)?;
            current_sum += tof_index;
            tof_indices.push(current_sum - 1);
        }
    }
    Ok(tof_indices)
}
