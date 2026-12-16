use super::binary::{HEADER_BYTES, TdfBinFileReader};
use lzf::decompress as lzf_decompress;
use timsrust_core::io::formats::binary::BinaryError;
use timsrust_core::{FrameIons, utils::reader::Reader};

const U32_SIZE: usize = std::mem::size_of::<u32>();
const BLOB_TYPE_SIZE: usize = std::mem::size_of::<u32>();

#[derive(Debug)]
pub(crate) struct TdfBlobReaderCompression1 {
    bin_file_reader: TdfBinFileReader,
    max_peaks_per_scan: usize,
}

impl TdfBlobReaderCompression1 {
    pub(super) fn new(
        bin_file_reader: TdfBinFileReader,
        max_peaks_per_scan: usize,
    ) -> Self {
        Self {
            bin_file_reader,
            max_peaks_per_scan,
        }
    }

    fn read_blob_at_offset(
        &self,
        offset: usize,
    ) -> Result<TdfBlobCompression1, TdfBlobReaderErrorCompression1> {
        let frame = self.bin_file_reader.frame(offset)?;
        Self::decode(&frame, self.max_peaks_per_scan)
    }

    fn decode(
        frame: &[u8],
        max_peaks_per_scan: usize,
    ) -> Result<TdfBlobCompression1, TdfBlobReaderErrorCompression1> {
        let scan_count = u32::from_le_bytes(
            frame[4..HEADER_BYTES]
                .try_into()
                .expect("checked header length"),
        ) as usize;
        let data = &frame[HEADER_BYTES..];
        if data.len() / U32_SIZE <= scan_count {
            return Err(TdfBlobReaderErrorCompression1::CorruptData);
        }
        let max_scan_bytes = max_peaks_per_scan
            .checked_mul(2 * U32_SIZE)
            .ok_or(TdfBlobReaderErrorCompression1::CorruptData)?;
        let mut scan_offsets = data
            .as_chunks::<U32_SIZE>()
            .0
            .iter()
            .take(scan_count + 1)
            .map(|&x| u32::from_le_bytes(x) as usize);
        let mut tdf_bytes = vec![];
        let mut last_offset = scan_count as u32 + 1;
        let mut scan_bytes = last_offset.to_le_bytes().to_vec();
        let mut start = scan_offsets
            .next()
            .ok_or(TdfBlobReaderErrorCompression1::CorruptData)?;
        if start < HEADER_BYTES + (scan_count + 1) * U32_SIZE
            || start > frame.len()
        {
            return Err(TdfBlobReaderErrorCompression1::CorruptData);
        }
        for end in scan_offsets {
            let compressed = frame
                .get(start..end)
                .ok_or(TdfBlobReaderErrorCompression1::CorruptData)?;
            start = end;
            if compressed.is_empty() {
                scan_bytes.extend(last_offset.to_le_bytes());
                continue;
            }
            let decompressed_bytes = lzf_decompress(compressed, max_scan_bytes)
                .map_err(|_| TdfBlobReaderErrorCompression1::Decompression)?;
            if decompressed_bytes.len() % U32_SIZE != 0 {
                return Err(TdfBlobReaderErrorCompression1::CorruptData);
            }
            last_offset += decompressed_bytes.len() as u32 / U32_SIZE as u32;
            scan_bytes.extend(last_offset.to_le_bytes());
            tdf_bytes.extend(decompressed_bytes);
        }
        let mut blob_bytes = scan_bytes;
        blob_bytes.extend(tdf_bytes);
        Ok(TdfBlobCompression1::new(std::borrow::Cow::Owned(
            blob_bytes,
        ))?)
    }
}

#[allow(private_interfaces)]
#[derive(Debug, thiserror::Error)]
pub(crate) enum TdfBlobReaderErrorCompression1 {
    #[error("{0}")]
    TdfBlobCompression1(#[from] TdfBlobError),
    #[error("Data is corrupt")]
    CorruptData,
    #[error("Decompression fails")]
    Decompression,
    #[error("{0}")]
    FileError(#[from] BinaryError),
    #[error("Corrupt frame")]
    CorruptFrame,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct TdfBlobCompression1 {
    bytes: Vec<u8>,
}

impl TdfBlobCompression1 {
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
            let index = index * BLOB_TYPE_SIZE;
            Some(Self::concatenate_bytes(
                self.bytes[index],
                self.bytes[index + 1],
                self.bytes[index + 2],
                self.bytes[index + 3],
            ))
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("Length {0} is not a multiple of {BLOB_TYPE_SIZE}")]
struct TdfBlobError(usize);

impl Reader<FrameIons> for TdfBlobReaderCompression1 {
    type Error = TdfBlobReaderErrorCompression1;

    fn get(&self, index: usize) -> Result<FrameIons, Self::Error> {
        let blob = self.read_blob_at_offset(index)?;
        let mut scan_offsets = vec![0];
        let mut intensities = vec![];
        let mut tof_indices = vec![];
        let mut start: usize = blob
            .get(0)
            .ok_or(TdfBlobReaderErrorCompression1::CorruptFrame)?
            as usize;
        let scan_count = start - 1;
        for i in 0..scan_count {
            let end = blob
                .get(i + 1)
                .ok_or(TdfBlobReaderErrorCompression1::CorruptFrame)?
                as usize;
            let mut tof_index = 0;
            for j in start..end {
                let value = blob
                    .get(j)
                    .ok_or(TdfBlobReaderErrorCompression1::CorruptFrame)?;
                let value = i32::from_le_bytes(value.to_le_bytes());
                if value > 0 {
                    intensities.push(value as u32);
                    tof_index -= 1;
                    tof_indices.push(-tof_index as u32);
                } else {
                    tof_index += value + 1;
                }
            }
            start = end;
            scan_offsets.push(intensities.len());
        }
        let frame_ions = FrameIons::new(
            scan_offsets,
            tof_indices.iter().map(|&x| x.try_into().unwrap()).collect(),
            intensities.iter().map(|&x| x.try_into().unwrap()).collect(),
        );
        Ok(frame_ions)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compression_one_uses_header_and_absolute_scan_offsets() {
        // One scan. LZF control 3 introduces four literal intensity bytes.
        let mut frame = [21u32, 1, 16, 21]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect::<Vec<_>>();
        frame.extend([3, 42, 0, 0, 0]);
        let blob = TdfBlobReaderCompression1::decode(&frame, 1).unwrap();
        assert_eq!(blob.get(0), Some(2));
        assert_eq!(blob.get(1), Some(3));
        assert_eq!(blob.get(2), Some(42));
        frame[12] = 22;
        assert!(TdfBlobReaderCompression1::decode(&frame, 1).is_err());
    }
}
