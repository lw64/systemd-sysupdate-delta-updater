use libcryptsetup_rs::{
    CryptInit, CryptParamsVerity, CryptParamsVerityRef,
    consts::{flags::CryptVerity, vals::EncryptionFormat},
};
use std::error::Error;
use std::os::fd::RawFd;
use std::{fs::File, os::fd::AsRawFd, path::PathBuf};

pub fn create_verity_image(
    data_file: &File,
    data_offset_bytes: usize,
    data_size_bytes: usize,
    verity_fd: RawFd,
    verity_salt: [u8; 32],
) -> Result<[u8; 32], Box<dyn Error>> {
    let data_path = PathBuf::from(format!("/proc/self/fd/{}", data_file.as_raw_fd()));
    let hash_device_path = PathBuf::from(format!("/proc/self/fd/{}", verity_fd));

    // FIXME: currently it's impossible to pass an offset for the data to dm-verity
    assert!(data_offset_bytes == 0);

    let params = CryptParamsVerity {
        hash_name: "sha256".to_string(),
        data_device: data_path,
        hash_device: None,
        fec_device: None,
        salt: Vec::from(verity_salt),
        hash_type: 1,
        data_block_size: 4096, // supposed to be partition sector size
        hash_block_size: 4096, // supposed to be partition sector size
        data_size: data_size_bytes as u64 / 4096, // this is actually the veritysetup --data-blocks option, so it'll be multiplied by data_block_size
        hash_area_offset: 0,
        fec_area_offset: 0,
        fec_roots: 0,
        flags: CryptVerity::CREATE_HASH,
    };

    let mut params_ref: CryptParamsVerityRef = (&params).try_into()?;
    let mut device = CryptInit::init(&hash_device_path)?;
    device.context_handle().format::<CryptParamsVerityRef>(
        EncryptionFormat::Verity,
        ("", ""),                            // cipher and mode
        None,                                // verity partition uuid
        libcryptsetup_rs::Either::Left(&[]), // volume key
        Some(&mut params_ref),
    )?;

    let mut root_hash: [u8; 32] = [0u8; 32];
    let (_key_slot, _key_size) = device.volume_key_handle().get(None, &mut root_hash, None)?;

    Ok(root_hash)
}

pub fn calculate_verity_size(image_size_bytes: usize) -> usize {
    let mut verity_size = 0;

    // verity header + offset until the beginning of data/hash blocks
    verity_size += 4096;

    let data_block_size = 4096;
    let hash_block_size = 4096;
    assert!(image_size_bytes.is_multiple_of(data_block_size));
    let mut n_data_blocks = image_size_bytes / data_block_size;

    loop {
        // hash blocks are also aligned to be offset at 4096, so need to ceil() them
        verity_size += ((n_data_blocks as f64 * 32_f64) / hash_block_size as f64).ceil() as usize
            * hash_block_size;
        n_data_blocks = (n_data_blocks as f64 / 128_f64).ceil() as usize;
        if n_data_blocks == 1 {
            break;
        }
    }

    verity_size
}
