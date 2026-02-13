use crate::manifest;

use futures::StreamExt;
use multipart_async_stream::{
    LendingIterator, MultipartStream, TryStreamExt, header::CONTENT_TYPE,
};
use reqwest::Client;
use std::cmp::min;
use std::fs::File;
use std::io::Seek;
use std::io::SeekFrom;
use std::io::Write;
use thiserror::Error;

const N_RANGES_PER_DOWNLOAD: usize = 800;

#[derive(Error, Debug)]
pub enum DownloadAndUpdateError {
    #[error(transparent)]
    ReqwestError(#[from] reqwest::Error),
    #[error(transparent)]
    IoError(#[from] std::io::Error),
    #[error("Downloaded range contains too many bytes")]
    RangeTooLarge,
    #[error("Delta download returned wrong content type")]
    WrongContentType,
}

async fn download_and_update_blocks_multirange(
    http_client: &Client,
    mut target_file: &File,
    target_offset_bytes: usize,
    ranges_to_download: &[(usize, u64)],
    url: &str,
) -> Result<(), DownloadAndUpdateError> {
    // First put together the Range header, it will look something like this:
    // Range: bytes=0-5,40-50
    let mut range_header = "bytes=".to_string();
    for (offset, n_chunks) in ranges_to_download {
        let start_bytes: u64 = *offset as u64 * (manifest::BLOCK_SIZE as u64);
        let end_bytes: u64 = start_bytes + ((manifest::BLOCK_SIZE as u64) * n_chunks) - 1;

        range_header.push_str(&format!("{}-{},", start_bytes, end_bytes));
    }
    // Remove the trailing "," char
    range_header.pop();

    // Fire off the HTTP range request
    let response = http_client
        .get(url)
        .header("Range", range_header)
        .send()
        .await?;
    let response = response.error_for_status()?;

    // Now things are getting fun, parse the Content-Type header from the response ...
    let content_type_header = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|h| h.to_str().ok());

    // ... and if it's a multi-range header (looking like this
    // `Content-Type: multipart/byteranges; boundary=3d6b6a416f9b5`) ...
    if content_type_header.is_some_and(|h| h.contains("multipart/byteranges")) {
        // ... extract the boundary string (the divider that marks the beginning/end
        // of ranges in the stream) ...
        let boundary_str = content_type_header
            .unwrap()
            .split("boundary=")
            .nth(1)
            .unwrap()
            .trim();
        let boundary_as_u8 = boundary_str.as_bytes().to_vec();

        // ... and pass it to MultipartStream to identify ranges for us.
        let mut ranges_stream = MultipartStream::new(response.bytes_stream(), &boundary_as_u8);
        let mut ranges_to_download_iter = ranges_to_download.iter();

        // Then loop through the ranges we receive and at the same time
        // through the ranges_to_download array (which is supposed to have one
        // entry for each range that we receive, in the same order as well) ...
        while let Some(Ok(part)) = ranges_stream.next().await
            && let Some((range_offset, range_n_chunks)) = ranges_to_download_iter.next()
        {
            let range_offset_bytes = target_offset_bytes + *range_offset * manifest::BLOCK_SIZE;
            let range_size_bytes = *range_n_chunks as usize * manifest::BLOCK_SIZE;

            // ... and for each new range, seek to the offset in our target file ...
            target_file.seek(SeekFrom::Start(range_offset_bytes as u64))?;

            // ... and stream the range into the file bit by bit ...
            let mut range_bytes_downloaded = 0;
            let mut body = part.body();
            while let Ok(Some(b)) = body.try_next().await {
                range_bytes_downloaded += b.len();
                // ... while carefully ensuring that the downloaded range is not
                // larger than it should be.
                if range_bytes_downloaded > range_size_bytes {
                    return Err(DownloadAndUpdateError::RangeTooLarge);
                }

                target_file.write_all(&b)?;
            }
        }
    // ... if we only requested a single range, we'll get either no Content-Type
    // header or `Content-Type: application/octet-stream` ...
    } else if content_type_header.is_none_or(|h| h == "application/octet-stream") {
        // ... make sure that a single range is actually what we requested ...
        assert!(ranges_to_download.len() == 1);

        let (range_offset, range_n_chunks) = ranges_to_download[0];
        let range_offset_bytes = target_offset_bytes + range_offset * manifest::BLOCK_SIZE;
        let range_size_bytes = range_n_chunks as usize * manifest::BLOCK_SIZE;

        // ... and now stream the range into the file the same way as we do above.
        target_file.seek(SeekFrom::Start(range_offset_bytes as u64))?;

        let mut range_bytes_downloaded = 0;
        let mut stream = response.bytes_stream();
        while let Some(Ok(b)) = stream.next().await {
            range_bytes_downloaded += b.len();
            if range_bytes_downloaded > range_size_bytes {
                return Err(DownloadAndUpdateError::RangeTooLarge);
            }

            target_file.write_all(&b)?;
        }
    } else {
        return Err(DownloadAndUpdateError::WrongContentType);
    }

    Ok(())
}

pub async fn download_and_update_blocks(
    target_file: File,
    target_offset_bytes: usize,
    downloads: Vec<(usize, u64)>,
    url: String,
) -> Result<(), DownloadAndUpdateError> {
    let client = reqwest::Client::new();

    let mut cur_range = 0;
    while cur_range < downloads.len() {
        let last_range = min(cur_range + N_RANGES_PER_DOWNLOAD, downloads.len());

        download_and_update_blocks_multirange(
            &client,
            &target_file,
            target_offset_bytes,
            &downloads[cur_range..last_range],
            &url,
        )
        .await?;

        cur_range += N_RANGES_PER_DOWNLOAD;
    }

    target_file.sync_data()?;

    Ok(())
}
