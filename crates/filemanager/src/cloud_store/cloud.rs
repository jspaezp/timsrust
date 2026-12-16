mod authenticate;

use crate::{CloudError, cloud_store::CloudProvider, runtime::block_on};

use object_store::ObjectStoreExt;
use std::sync::Arc;
use tokio::io::AsyncWriteExt;

/// Size of each `get_range` request used by `download_to`.
///
/// Bounded chunk size keeps each HTTP request short enough that connection
/// idle timeouts and server-side stream limits cannot silently truncate a
/// large download mid-flight.
const DOWNLOAD_CHUNK_SIZE: usize = 100 * 1024 * 1024;

#[derive(Debug)]
pub(crate) struct CloudObject {
    store: Arc<dyn object_store::ObjectStore>,
    path: object_store::path::Path,
    base: String,
    e_tag: Option<String>,
}

impl CloudObject {
    pub(crate) fn new(url: impl AsRef<str>) -> Result<Self, CloudError> {
        let (store, path, base) =
            CloudProvider::authenticate_store(url.as_ref())?;
        Ok(CloudObject {
            store,
            path,
            base,
            e_tag: None,
        })
    }

    pub(crate) fn from_meta(
        store: Arc<dyn object_store::ObjectStore>,
        meta: &object_store::ObjectMeta,
    ) -> Self {
        Self {
            store,
            path: meta.location.clone(),
            base: String::new(),
            e_tag: meta.e_tag.clone(),
        }
    }

    #[allow(clippy::len_without_is_empty)]
    pub(crate) fn len(&self) -> Result<usize, CloudError> {
        let meta = block_on(self.store.head(&self.path))
            .map_err(|e| CloudError::ThirdParty(Box::new(e)))?;
        usize::try_from(meta.size)
            .map_err(|e| CloudError::ThirdParty(Box::new(e)))
    }

    pub(crate) fn children(&self) -> Result<Vec<String>, CloudError> {
        let mut children = vec![];
        let prefix = Some(self.path.clone());
        let list_result =
            block_on(self.store.list_with_delimiter(prefix.as_ref()))
                .map_err(|e| CloudError::ThirdParty(Box::new(e)))?;
        for obj in list_result.objects {
            children.push(format!("{}/{}", self.base, obj.location));
        }
        for prefix in list_result.common_prefixes {
            children.push(format!("{}/{}/", self.base, prefix));
        }
        Ok(children)
    }

    pub(crate) fn range(
        &self,
        range: std::ops::Range<usize>,
    ) -> Result<Vec<u8>, CloudError> {
        if range.is_empty() {
            return Ok(Vec::new());
        }
        let options = object_store::GetOptions {
            range: Some(object_store::GetRange::Bounded(
                range.start as u64..range.end as u64,
            )),
            if_match: self.e_tag.clone(),
            ..Default::default()
        };
        let data = block_on(async {
            self.store
                .get_opts(&self.path, options)
                .await?
                .bytes()
                .await
        })
        .map_err(|e| CloudError::ThirdParty(Box::new(e)))?;
        if data.len() != range.len() {
            return Err(CloudError::ThirdParty(Box::new(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "object store returned an incorrect range length",
            ))));
        }
        Ok(data.to_vec())
    }

    pub(crate) fn download_to(
        &self,
        dest: &std::path::Path,
    ) -> Result<(), CloudError> {
        let expected_size = match self.len() {
            Ok(n) => n,
            Err(_) => return Ok(()), // Object doesn't exist, skip download
        };
        block_on(async {
            if let Some(parent) = dest.parent() {
                tokio::fs::create_dir_all(parent)
                    .await
                    .map_err(|e| CloudError::ThirdParty(Box::new(e)))?;
            }
            let mut file = tokio::fs::File::create(dest)
                .await
                .map_err(|e| CloudError::ThirdParty(Box::new(e)))?;

            let mut bytes_written: usize = 0;
            let mut offset: usize = 0;
            while offset < expected_size {
                let end = (offset + DOWNLOAD_CHUNK_SIZE).min(expected_size);
                let bytes = self
                    .store
                    .get_range(&self.path, offset as u64..end as u64)
                    .await
                    .map_err(|e| CloudError::ThirdParty(Box::new(e)))?;
                if bytes.len() != end - offset {
                    return Err(CloudError::ThirdParty(Box::new(
                        std::io::Error::new(
                            std::io::ErrorKind::UnexpectedEof,
                            format!(
                                "short range response: requested {} bytes at offset {}, got {}",
                                end - offset,
                                offset,
                                bytes.len()
                            ),
                        ),
                    )));
                }
                file.write_all(&bytes)
                    .await
                    .map_err(|e| CloudError::ThirdParty(Box::new(e)))?;
                bytes_written += bytes.len();
                offset = end;
            }

            file.sync_data()
                .await
                .map_err(|e| CloudError::ThirdParty(Box::new(e)))?;

            let actual_size = file
                .metadata()
                .await
                .map_err(|e| CloudError::ThirdParty(Box::new(e)))?
                .len() as usize;

            if actual_size != expected_size {
                return Err(CloudError::ThirdParty(Box::new(
                    std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        format!(
                            "truncated download: expected {} bytes, ranges delivered {}, on-disk {}",
                            expected_size, bytes_written, actual_size
                        ),
                    ),
                )));
            }
            Ok(())
        })
    }

    pub(crate) fn upload_bytes(
        &self,
        bytes: Vec<u8>,
    ) -> Result<(), CloudError> {
        block_on(async move {
            self.store
                .put(&self.path, bytes.into())
                .await
                .map_err(|e| CloudError::ThirdParty(Box::new(e)))?;
            Ok(())
        })
    }

    pub(crate) fn upload_from(
        &self,
        src: impl AsRef<std::path::Path>,
    ) -> Result<(), CloudError> {
        let src = src.as_ref();
        block_on(async {
            let mut file = tokio::fs::File::open(src)
                .await
                .map_err(|e| CloudError::ThirdParty(Box::new(e)))?;

            let mut writer = object_store::buffered::BufWriter::new(
                self.store.clone(),
                self.path.clone(),
            );

            tokio::io::copy(&mut file, &mut writer)
                .await
                .map_err(|e| CloudError::ThirdParty(Box::new(e)))?;

            writer
                .shutdown()
                .await
                .map_err(|e| CloudError::ThirdParty(Box::new(e)))?;

            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn object_store_round_trip() -> Result<(), Box<dyn std::error::Error>> {
        let object = CloudObject {
            store: Arc::new(object_store::memory::InMemory::new()),
            path: "run.d/analysis.tdf_bin".into(),
            base: String::new(),
            e_tag: None,
        };
        object.upload_bytes(b"0123456789".to_vec())?;
        assert_eq!(object.len()?, 10);
        assert_eq!(object.range(2..6)?, b"2345");
        assert_eq!(object.range(8..10)?, b"89");

        let dir = tempfile::tempdir()?;
        let path = dir.path().join("copy.bin");
        object.download_to(&path)?;
        assert_eq!(std::fs::read(&path)?, b"0123456789");
        std::fs::write(&path, b"new")?;
        object.upload_from(&path)?;
        assert_eq!(object.range(0..3)?, b"new");
        Ok(())
    }
}
