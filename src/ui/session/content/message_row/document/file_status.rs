use tdlib::types::File;
use FileStatus::*;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum FileStatus {
    Downloading(f64),
    Uploading(f64),
    CanBeDownloaded,
    Downloaded,
}

impl From<&File> for FileStatus {
    fn from(file: &File) -> Self {
        let local = &file.local;
        let remote = &file.remote;

        let size = file.size.max(file.expected_size) as u64;
        let has_local_file = local.is_downloading_completed
            && !local.path.is_empty()
            && std::path::Path::new(&local.path).exists();

        if local.is_downloading_active {
            let progress = if size > 0 {
                (local.downloaded_size as f64 / size as f64).clamp(0.0, 1.0)
            } else {
                0.0
            };
            Downloading(progress)
        } else if remote.is_uploading_active {
            let progress = if size > 0 {
                (remote.uploaded_size as f64 / size as f64).clamp(0.0, 1.0)
            } else {
                0.0
            };
            Uploading(progress)
        } else if has_local_file {
            Downloaded
        } else if local.can_be_downloaded {
            CanBeDownloaded
        } else {
            log::warn!("Unexpected non-downloadable file state for file {}", file.id);
            CanBeDownloaded
        }
    }
}
