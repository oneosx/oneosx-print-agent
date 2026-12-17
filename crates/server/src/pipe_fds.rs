//! Passes two pipe ends to a child process as file descriptors 3 and 4,
//! where Chromium's `--remote-debugging-pipe` expects them.

#![allow(unsafe_code)]

use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt as _;
use std::process::Command;

/// Makes `read` the child's fd 3 and `write` its fd 4. Both must stay open
/// until the command is spawned.
pub fn pass_as_3_and_4(command: &mut Command, read: &impl AsRawFd, write: &impl AsRawFd) {
    let (read, write) = (read.as_raw_fd(), write.as_raw_fd());
    // SAFETY: the hook runs in the forked child before `exec` and only calls
    // async-signal-safe functions (`fcntl`, `dup2`) on descriptors the
    // parent keeps open until `spawn` returns; it allocates nothing.
    unsafe {
        command.pre_exec(move || {
            // Copy both above 4 first, so placing one cannot overwrite the
            // other. The copies close on exec; `dup2` targets do not.
            // SAFETY: plain descriptor syscalls, see above.
            let high_read = check(libc::fcntl(read, libc::F_DUPFD_CLOEXEC, 10))?;
            // SAFETY: as above.
            let high_write = check(libc::fcntl(write, libc::F_DUPFD_CLOEXEC, 10))?;
            // SAFETY: as above.
            check(libc::dup2(high_read, 3))?;
            // SAFETY: as above.
            check(libc::dup2(high_write, 4))?;
            Ok(())
        });
    }
}

fn check(result: libc::c_int) -> io::Result<libc::c_int> {
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}
