use std::io;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};

#[derive(Debug, Clone, Copy)]
pub struct CopyOptions {
    pub buf_size: usize,
    pub brutal_shutdown: bool,
    pub enable_zero_copy: bool,
}

pub async fn copy_one_way(mut reader: OwnedReadHalf, mut writer: OwnedWriteHalf, opts: CopyOptions) -> io::Result<u64> {
    #[cfg(target_os = "linux")]
    {
        if opts.enable_zero_copy {
            match crate::io::linux::splice_copy(&mut reader, &mut writer).await {
                Ok(n) => return Ok(n),
                Err(e) if e.kind() == io::ErrorKind::InvalidInput => {
                    // Fallback to buffered copy.
                    log::debug!("zero-copy unavailable, fallback: {}", e);
                }
                Err(e) => return Err(e),
            }
        }
    }

    buffered_copy(&mut reader, &mut writer, opts.buf_size).await
}

async fn buffered_copy(reader: &mut OwnedReadHalf, writer: &mut OwnedWriteHalf, buf_size: usize) -> io::Result<u64> {
    let mut buf = vec![0u8; buf_size.max(1024)];
    let mut total = 0u64;

    loop {
        let n = reader.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        writer.write_all(&buf[..n]).await?;
        total += n as u64;
    }

    writer.shutdown().await?;
    Ok(total)
}

#[cfg(target_os = "linux")]
mod linux {
    use std::io;
    use std::os::unix::io::{AsRawFd, RawFd};

    use tokio::io::{AsyncWriteExt, Interest};
    use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};

    pub(super) struct Pipe {
        rd: RawFd,
        wr: RawFd,
    }

    impl Pipe {
        pub fn new() -> io::Result<Self> {
            let mut fds = [0i32; 2];
            let rc = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) };
            if rc != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Self { rd: fds[0], wr: fds[1] })
        }
    }

    impl Drop for Pipe {
        fn drop(&mut self) {
            unsafe {
                libc::close(self.rd);
                libc::close(self.wr);
            }
        }
    }

    #[inline]
    fn splice_n(r: RawFd, w: RawFd, n: usize) -> isize {
        unsafe {
            libc::splice(
                r,
                std::ptr::null_mut(),
                w,
                std::ptr::null_mut(),
                n,
                libc::SPLICE_F_MOVE | libc::SPLICE_F_NONBLOCK,
            )
        }
    }

    pub async fn splice_copy(reader: &mut OwnedReadHalf, writer: &mut OwnedWriteHalf) -> io::Result<u64> {
        let pipe = Pipe::new()?;
        let mut pending = 0usize;
        let mut total = 0u64;

        let src = reader.as_ref();
        let dst = writer.as_ref();

        loop {
            if pending == 0 {
                let n = src
                    .async_io(Interest::READABLE, || {
                        let rc = splice_n(src.as_raw_fd(), pipe.wr, isize::MAX as usize);
                        if rc >= 0 {
                            Ok(rc as usize)
                        } else {
                            Err(io::Error::last_os_error())
                        }
                    })
                    .await?;

                if n == 0 {
                    break;
                }

                pending = n;
            }

            while pending > 0 {
                let n = dst
                    .async_io(Interest::WRITABLE, || {
                        let rc = splice_n(pipe.rd, dst.as_raw_fd(), pending);
                        if rc >= 0 {
                            Ok(rc as usize)
                        } else {
                            Err(io::Error::last_os_error())
                        }
                    })
                    .await?;

                if n == 0 {
                    return Err(io::ErrorKind::WriteZero.into());
                }

                pending -= n;
                total += n as u64;
            }
        }

        writer.shutdown().await?;
        Ok(total)
    }
}
