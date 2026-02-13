# systemd sysupdate delta updater

A pull backend for the io.systemd.PullWorker varlink API that provides the
https+delta backend.

Copies and updates an existing file system image by detecting changed blocks
and pulling them from a remote file system image. Changed blocks are pulled
via HTTP range requests from the remote image. A delta-manifest including the
hashes of the blocks must be provided on the remote side to that the block
information.

## Running the backend

Build with RUSTFLAGS="--cfg tokio_allow_from_blocking_fd" 

Note that this only be started via systemd socket activation right now.
