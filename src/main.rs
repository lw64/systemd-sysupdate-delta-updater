mod downloader;
mod manifest;
mod updater;
mod util;
mod varlink;
mod verity;

use std::error::Error;

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    varlink::server_run().await
}
