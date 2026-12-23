use std::fmt;
use std::io;

use conversation_protocol::MAX_CLIENT_FRAME_BYTES;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

#[derive(Debug)]
pub enum FrameError {
    Io(io::Error),
    InvalidLength(usize),
    Truncated,
}

impl fmt::Display for FrameError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "frame I/O failed: {error}"),
            Self::InvalidLength(length) => write!(
                formatter,
                "frame length must be within 1..={MAX_CLIENT_FRAME_BYTES}, got {length}"
            ),
            Self::Truncated => formatter.write_str("framed input ended before a complete frame"),
        }
    }
}

impl std::error::Error for FrameError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::InvalidLength(_) | Self::Truncated => None,
        }
    }
}

/// Reads one frame at a time. A dropped `read_frame` keeps the bytes it already took, so a
/// frame may be read across several competing `select!` branches.
pub struct FrameReader<R> {
    reader: R,
    header: [u8; 4],
    payload: Option<Vec<u8>>,
    offset: usize,
}

impl<R> FrameReader<R>
where
    R: AsyncRead + Unpin,
{
    pub fn new(reader: R) -> Self {
        Self {
            reader,
            header: [0; 4],
            payload: None,
            offset: 0,
        }
    }

    pub async fn read_frame(&mut self) -> Result<Option<Vec<u8>>, FrameError> {
        if self.payload.is_none() {
            if !read_complete(&mut self.reader, &mut self.header, &mut self.offset).await? {
                return Ok(None);
            }
            let length = u32::from_be_bytes(self.header) as usize;
            validate_length(length)?;
            self.payload = Some(vec![0; length]);
            self.offset = 0;
        }
        let payload = self.payload.as_mut().expect("the header was read");
        if !read_complete(&mut self.reader, payload, &mut self.offset).await? {
            return Err(FrameError::Truncated);
        }
        self.offset = 0;
        Ok(self.payload.take())
    }
}

pub struct FrameWriter<W> {
    writer: W,
}

impl<W> FrameWriter<W>
where
    W: AsyncWrite + Unpin,
{
    pub fn new(writer: W) -> Self {
        Self { writer }
    }

    pub async fn write_frame(&mut self, payload: &[u8]) -> Result<(), FrameError> {
        self.write_frame_with_ack(payload, || {}).await
    }

    pub async fn write_frame_with_ack<F>(
        &mut self,
        payload: &[u8],
        on_written: F,
    ) -> Result<(), FrameError>
    where
        F: FnOnce(),
    {
        validate_length(payload.len())?;
        let length = u32::try_from(payload.len()).expect("frame length is capped at 512 KiB");
        self.writer
            .write_all(&length.to_be_bytes())
            .await
            .map_err(FrameError::Io)?;
        self.writer
            .write_all(payload)
            .await
            .map_err(FrameError::Io)?;
        on_written();
        self.writer.flush().await.map_err(FrameError::Io)
    }
}

async fn read_complete<R>(
    reader: &mut R,
    bytes: &mut [u8],
    offset: &mut usize,
) -> Result<bool, FrameError>
where
    R: AsyncRead + Unpin,
{
    while *offset < bytes.len() {
        let count = reader
            .read(&mut bytes[*offset..])
            .await
            .map_err(FrameError::Io)?;
        if count == 0 {
            return if *offset == 0 {
                Ok(false)
            } else {
                Err(FrameError::Truncated)
            };
        }
        *offset += count;
    }
    Ok(true)
}

fn validate_length(length: usize) -> Result<(), FrameError> {
    if (1..=MAX_CLIENT_FRAME_BYTES).contains(&length) {
        Ok(())
    } else {
        Err(FrameError::InvalidLength(length))
    }
}
