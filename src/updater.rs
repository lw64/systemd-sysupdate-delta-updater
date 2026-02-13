use crate::downloader;
use crate::manifest;
use crate::util;
use crate::verity;

use std::io::Seek;
use std::io::SeekFrom;
use std::{fs::File, io::Read, os::fd::AsRawFd};
use thiserror::Error;

pub struct FileWithOffsetAndSize {
    pub file: File,
    pub offset: usize,
    pub size: usize,
}

fn copy_block(
    mut source: &File,
    source_offset_bytes: usize,
    mut target: &File,
    target_offset_bytes: usize,
) -> Result<(), Box<dyn std::error::Error>> {
    source.seek(SeekFrom::Start(source_offset_bytes as u64))?;
    let mut source_take = source.take(manifest::BLOCK_SIZE as u64);

    target.seek(SeekFrom::Start(target_offset_bytes as u64))?;

    std::io::copy(&mut source_take, &mut target)?;

    Ok(())
}

async fn update_image_with_block_mapping(
    old_image: &FileWithOffsetAndSize,
    target_file: &File,
    target_offset_bytes: usize,
    new_image_url: &str,
    new_blocks_to_old_blocks: Vec<u64>,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut n_chunks_cur_download = 0;
    let mut begin_block_cur_download = 0;
    let mut ranges_to_download = Vec::new();

    for (target_block_num, source_block_num) in new_blocks_to_old_blocks.iter().enumerate() {
        if *source_block_num == u64::MAX {
            if n_chunks_cur_download == 0 {
                begin_block_cur_download = target_block_num;
                n_chunks_cur_download = 1;
            } else {
                n_chunks_cur_download += 1;
            }
        } else if n_chunks_cur_download > 0 {
            ranges_to_download.push((begin_block_cur_download, n_chunks_cur_download));
            n_chunks_cur_download = 0;
        }
    }

    if n_chunks_cur_download > 0 {
        ranges_to_download.push((begin_block_cur_download, n_chunks_cur_download));
    }

    // As an optimization we start downloading right now in an async task, and
    // copy from the old to the new image at the same time.
    //
    // Also ideally writing downloaded data to disk would not block downloading.
    // For that we trust the kernel to do its caching thing though, it should
    // pretty much do this for us already.
    println!("Now copying unchanged blocks and downloading changed ones");
    let download_task = tokio::task::spawn(downloader::download_and_update_blocks(
        util::clone_file_for_thread(target_file)?,
        target_offset_bytes,
        ranges_to_download.to_vec(),
        new_image_url.to_string(),
    ));

    for (target_block_num, source_block_num) in new_blocks_to_old_blocks.iter().enumerate() {
        if *source_block_num != u64::MAX {
            let source_offset_bytes =
                old_image.offset + (*source_block_num as usize * manifest::BLOCK_SIZE);
            assert!(
                (source_offset_bytes + manifest::BLOCK_SIZE) <= (old_image.offset + old_image.size)
            );

            let copy_target_offset_bytes =
                target_offset_bytes + target_block_num * manifest::BLOCK_SIZE;

            copy_block(
                &old_image.file,
                source_offset_bytes,
                target_file,
                copy_target_offset_bytes,
            )?;
        }
    }

    download_task.await??;

    // Adrian says we still need to sync the data, even though we read back
    // afterwards (the kernel always lies)
    target_file.sync_data()?;

    Ok(())
}

#[derive(Error, Debug)]
enum ManifestDownloadError {
    #[error(transparent)]
    ReqwestError(#[from] reqwest::Error),
    #[error(transparent)]
    ZvariantError(#[from] zvariant::Error),
}

async fn download_manifest(
    new_image_manifest_url: String,
) -> Result<manifest::Manifest, ManifestDownloadError> {
    let response = reqwest::get(new_image_manifest_url).await?;
    let response = response.error_for_status()?;

    let body_bytes = response.bytes().await?;
    let manifest = manifest::read_manifest(body_bytes)?;

    Ok(manifest)
}

pub async fn delta_update_image(
    old_image: &mut FileWithOffsetAndSize,
    target: &mut FileWithOffsetAndSize,
    checksum: [u8; 32],
    new_image_url: &str,
    new_image_manifest_url: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    println!("Downloading delta manifest and reading old image to get block hashes");

    let download_task = tokio::task::spawn(download_manifest(new_image_manifest_url.to_string()));

    let old_image_block_hashes = manifest::read_image_block_hashes_from_file(old_image)?;
    let old_image_hashes_to_blocks =
        manifest::hashes_to_blocks_map_from_block_hashes(old_image_block_hashes);

    let new_image_manifest = download_task.await??;
    let new_image_block_hashes = new_image_manifest.block_hashes;

    let (n_blocks_avail_in_old_image, new_blocks_to_old_blocks) =
        manifest::get_new_to_old_block_mapping(old_image_hashes_to_blocks, new_image_block_hashes);

    let n_blocks_new_image = new_blocks_to_old_blocks.len();
    let new_image_size_bytes = n_blocks_new_image * manifest::BLOCK_SIZE;

    println!(
        "Percentage of blocks avail from existing image: {}",
        n_blocks_avail_in_old_image as f32 / n_blocks_new_image as f32
    );
    println!(
        "Download size: {} MiB",
        ((n_blocks_new_image - n_blocks_avail_in_old_image) * manifest::BLOCK_SIZE) / 1024 / 1024
    );

    let verity_data_size_bytes = verity::calculate_verity_size(new_image_size_bytes);
    let final_size_bytes = new_image_size_bytes + verity_data_size_bytes;
    println!(
        "Final image size will be: {} (image) + {} (verity) = {} bytes",
        new_image_size_bytes, verity_data_size_bytes, final_size_bytes
    );
    if final_size_bytes > target.size {
        return Err(format!(
            "Final image size will be larger than max size ({} bytes)",
            target.size
        )
        .into());
    }

    // Now that we know the final size will not exceed target.size, we
    // start writing to the target. This means:
    //
    // 1) For copying from the existing image to the target image, we won't exceed
    // it, because that's simply reading the new_blocks_to_old_blocks array, which
    // we just checked in the final_size_bytes check (new_image_size_bytes is derived
    // from new_blocks_to_old_blocks).
    // 2) For the blocks that we download, we create the ranges_to_download array
    // (again by reading the new_blocks_to_old_blocks array) and then make sure the
    // range-downloads don't exceed the size of the ranges in ranges_to_download.
    //
    // -> There's no need to pass target.size here.
    update_image_with_block_mapping(
        old_image,
        &target.file,
        target.offset,
        new_image_url,
        new_blocks_to_old_blocks,
    )
    .await?;

    println!("Now creating and validating checksum of updated image");
    let sha256sum = util::measure_sha256sum(&target.file, target.offset, new_image_size_bytes)?;
    if checksum != sha256sum {
        return Err("sha256sum of updated image doesn't match the one we got passed".into());
    }

    // ... 3) For dm-verity we do another special thing: To ensure that dm-verity
    // doesn't misbehave and write more data than what we calculated above, we
    // create a memfd with the calculated verity_data_size_bytes and pass dm-verity
    // the FD to that memfd.
    println!("Now creating new verity data, using image checksum as salt");
    let verity_memfd = util::new_sealed_size_memfd(verity_data_size_bytes)?;
    let verity_salt = sha256sum;
    let verity_offset_bytes = target.offset + new_image_size_bytes;

    let root_hash = verity::create_verity_image(
        &target.file,
        target.offset,
        new_image_size_bytes,
        verity_memfd.as_raw_fd(),
        verity_salt,
    )?;
    util::print_hexarray("dm-verity root hash: ", &root_hash);

    target
        .file
        .seek(SeekFrom::Start(verity_offset_bytes as u64))?;
    std::io::copy(&mut verity_memfd.into_file(), &mut target.file)?;

    Ok(())
}
