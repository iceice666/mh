use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::time::{Instant, Sleep};

/// A connection that fails when nothing arrives for some time. A cut network says
/// nothing by itself. It counts bytes and not messages, because a large message can
/// take longer.
pub struct Alive<S> {
    inner: S,
    limit: Duration,
    end: Pin<Box<Sleep>>,
}

impl<S> Alive<S> {
    pub fn new(inner: S, limit: Duration) -> Self {
        Self {
            inner,
            limit,
            end: Box::pin(tokio::time::sleep(limit)),
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Alive<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match Pin::new(&mut self.inner).poll_read(cx, buf) {
            Poll::Ready(result) => {
                let end = Instant::now() + self.limit;
                self.end.as_mut().reset(end);
                Poll::Ready(result)
            }
            Poll::Pending => self.end.as_mut().poll(cx).map(|()| {
                let error = "the other side is silent";
                Err(io::Error::new(io::ErrorKind::TimedOut, error))
            }),
        }
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Alive<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn only_silence_ends_it() {
        let (mut far, near) = tokio::io::duplex(8);
        let mut near = Alive::new(near, Duration::from_secs(30));
        let mut byte = [0];
        for _ in 0..3 {
            let (sent, got) = tokio::join!(
                async {
                    tokio::time::sleep(Duration::from_secs(20)).await;
                    far.write_all(b"x").await
                },
                near.read_exact(&mut byte)
            );
            sent.unwrap();
            got.unwrap();
        }
        let error = near.read_exact(&mut byte).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }
}
