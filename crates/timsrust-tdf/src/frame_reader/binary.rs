use std::borrow::Cow;
use std::io::{Error, ErrorKind};
use timsrust_core::io::formats::binary::{BinaryError, BinaryReader};

pub(super) const HEADER_BYTES: usize = 8;
// A distant next offset may include padding. Probe the header before
// fetching such a span over the network.
const MAX_SPECULATIVE_READ: usize = 8 * 1024 * 1024;

#[derive(Debug)]
pub(super) struct TdfBinFileReader {
    binary: BinaryReader,
    offsets: Vec<usize>,
}

impl TdfBinFileReader {
    pub(super) fn new(
        binary: BinaryReader,
        offsets: impl Iterator<Item = usize>,
    ) -> Self {
        let mut offsets: Vec<_> = offsets.collect();
        offsets.sort_unstable();
        Self { binary, offsets }
    }

    /// Bound the read by the next physical frame, independent of frame ID.
    /// The length in the header includes the header but excludes any padding.
    pub(super) fn frame(
        &self,
        start: usize,
    ) -> Result<Cow<'_, [u8]>, BinaryError> {
        let next = self.offsets.partition_point(|&offset| offset <= start);
        let end = self
            .offsets
            .get(next)
            .copied()
            .unwrap_or(self.binary.len())
            .min(self.binary.len());
        let span = end.saturating_sub(start);
        if span < HEADER_BYTES {
            return Err(Error::new(
                ErrorKind::UnexpectedEof,
                "truncated TDF frame header",
            )
            .into());
        }
        match self.binary.view_range(start..end) {
            Ok(bytes) => Ok(Cow::Borrowed(&bytes[..frame_len(bytes, span)?])),
            Err(BinaryError::ViewUnavailable) => {
                let first = if span > MAX_SPECULATIVE_READ {
                    HEADER_BYTES
                } else {
                    span
                };
                let mut bytes = self.binary.read_range(start..start + first)?;
                let len = frame_len(&bytes, span)?;
                while bytes.len() < len {
                    let chunk = (len - bytes.len()).min(MAX_SPECULATIVE_READ);
                    let pos = start + bytes.len();
                    bytes.extend_from_slice(
                        &self.binary.read_range(pos..pos + chunk)?,
                    );
                }
                bytes.truncate(len);
                Ok(Cow::Owned(bytes))
            },
            Err(error) => Err(error),
        }
    }
}

fn frame_len(bytes: &[u8], span: usize) -> Result<usize, BinaryError> {
    let len = u32::from_le_bytes(
        bytes[..4].try_into().expect("checked header length"),
    ) as usize;
    if !(HEADER_BYTES..=span).contains(&len) {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "invalid TDF frame length",
        )
        .into());
    }
    Ok(len)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn physical_offsets_bound_frames() -> Result<(), BinaryError> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/test.d/analysis.tdf_bin");
        let binary = BinaryReader::from(&path)?;
        // First frame occupies 48 bytes. Duplicate offsets may represent empty frames.
        let file = TdfBinFileReader::new(binary, [60, 0, 0].into_iter());
        assert_eq!(file.frame(0)?.len(), 48);
        let file = TdfBinFileReader::new(
            BinaryReader::from(&path)?,
            [47, 0].into_iter(),
        );
        assert!(file.frame(0).is_err());
        let partial = BinaryReader::from(path)?.slice(0..47)?;
        let file = TdfBinFileReader::new(partial, [0].into_iter());
        assert!(file.frame(0).is_err());
        assert!(file.frame(44).is_err());
        assert!(file.frame(usize::MAX).is_err());
        Ok(())
    }
}
