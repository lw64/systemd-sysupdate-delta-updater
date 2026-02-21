#![allow(non_snake_case)]

use crate::manifest;
use crate::updater;
use crate::util;

use serde::{Deserialize, Serialize};
use std::error::Error;
use std::fs::File;
use std::os::fd::FromRawFd;
use std::os::fd::OwnedFd;
use std::os::fd::RawFd;
use zlink::{Reply, ReplyError};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
struct PullInstance {
    offset: Option<i64>,
    maxSize: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, ReplyError)]
#[zlink(interface = "io.systemd.PullWorker")]
pub enum PullWorkerError {
    InvalidParameters,
    PullError,
}

#[derive(Debug, Deserialize)]
struct PullArgs {
    // URL to download from
    source: String,
    // Instances to reuse data from for delta-updating
    instances: Option<Vec<PullInstance>>,
    // Start offset for data in destination
    offset: Option<i64>,
    // Maximum size of written data
    maxSize: Option<i64>,
    checksum: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "method", content = "parameters")]
enum PullWorkerMethod {
    #[serde(rename = "io.systemd.PullWorker.PullFile")]
    Pull(PullArgs),
}

fn check_pull_arguments(
    source: &str,
    instances: Option<&Vec<PullInstance>>,
    offset: Option<i64>,
    maxSize: Option<i64>,
    checksum: Option<&String>,
    fds: &[OwnedFd],
) -> Result<(), Box<dyn Error>> {
    if checksum.is_none() {
        Err("Checksum must be passed when using delta updater".into())
    } else if source.is_empty() {
        Err("Source URL must be passed".into())
    } else if instances.as_ref().is_none_or(|i| i.is_empty()) {
        Err("At least one instance must be passed".into())
    // FIXME: passing an offset is disallowed right now, the real check is below
    } else if offset.is_some() {
        Err("Offset in the target image passed, dm-verity can't read data at an offset".into())
    //} else if offset.is_some_and(|o| o < 0) {
    //    Err("Offset must be positive number".into())
    } else if maxSize
        .is_some_and(|s| s < 0 || !(s as u32).is_multiple_of(manifest::BLOCK_SIZE as u32))
    {
        Err("Passed maxSize is not divisible by block size".into())
    } else if fds.len() != 2 {
        Err("Two FDs must be passed to Pull()".into())
    } else {
        Ok(())
    }
}

async fn handle_pull(args: &PullArgs, mut fds: Vec<OwnedFd>) -> Result<Reply<()>, Box<dyn Error>> {
    let PullArgs {
        source,
        instances,
        offset,
        maxSize,
        checksum,
    } = args;

    check_pull_arguments(
        source,
        instances.as_ref(),
        *offset,
        *maxSize,
        checksum.as_ref(),
        &fds,
    )?;

    let target_file = File::from(fds.remove(0));
    let target_file_size = match maxSize {
        Some(size) => *size,
        None => target_file.metadata()?.len() as i64,
    };

    let mut target_image = updater::FileWithOffsetAndSize {
        file: target_file,
        offset: offset.unwrap_or(0) as usize,
        size: target_file_size as usize,
    };

    if target_image.offset != 0 {
        return Err(
            "Offset in the target image passed, dm-verity can't read data at an offset".into(),
        );
    }

    let instances = instances.as_ref().unwrap();
    let first_instance = &instances[0];
    let first_instance_file = File::from(fds.remove(0));
    let first_instance_file_size = match maxSize {
        Some(size) => *size,
        None => first_instance_file.metadata()?.len() as i64,
    };

    let mut old_image = updater::FileWithOffsetAndSize {
        file: first_instance_file,
        offset: first_instance.offset.unwrap_or(0) as usize,
        size: first_instance_file_size as usize,
    };

    let checksum = match (*util::decode_hex(checksum.as_deref().unwrap())?).try_into() {
        Err(_) => return Err("Failed to decode checksum string".into()),
        Ok(res) => res,
    };

    updater::delta_update_image(
        &mut old_image,
        &mut target_image,
        checksum,
        source,
        &format!("{source}.manifest"),
    )
    .await?;

    Ok(Reply::new(None))
}

pub async fn server_run() -> Result<(), Box<dyn Error>> {
    // FIXME: parse systemd socket activation ENV variables to get the fd
    let raw_fd: RawFd = 3;
    let owned_fd: OwnedFd = unsafe { OwnedFd::from_raw_fd(raw_fd) };

    let std_stream: std::os::unix::net::UnixStream = owned_fd.into();
    std_stream.set_nonblocking(true)?;
    let tokio_stream = tokio::net::UnixStream::from_std(std_stream)?;
    let zlink_stream = tokio_stream.into();

    let connection: zlink::Connection<zlink::unix::Stream> = zlink::Connection::new(zlink_stream);

    let (mut read_conn, mut write_conn) = connection.split();

    loop {
        let (call, fds) = match read_conn.receive_call::<PullWorkerMethod>().await {
            Err(zlink::Error::UnexpectedEof) => return Ok(()),
            Err(err) => return Err(err.into()),
            Ok(ret) => ret,
        };

        let result = match call.method() {
            PullWorkerMethod::Pull(args) => handle_pull(args, fds).await,
        };

        match result {
            Ok(reply) => write_conn.send_reply(&reply, Vec::new()).await?,
            Err(error) => {
                eprintln!("Error: {}", error);
                write_conn
                    .send_error(&PullWorkerError::PullError, Vec::new())
                    .await?;
            }
        }
    }
}
