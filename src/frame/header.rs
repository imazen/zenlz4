use crate::xxhash32::XxHash32;

use super::Error;
use std::io::{self, Read, Write};

const FLG_RESERVED_MASK: u8 = 0b0000_0010;
const FLG_VERSION_MASK: u8 = 0b1100_0000;
const FLG_SUPPORTED_VERSION_BITS: u8 = 0b0100_0000;

const FLG_INDEPENDENT_BLOCKS: u8 = 0b0010_0000;
const FLG_BLOCK_CHECKSUMS: u8 = 0b0001_0000;
const FLG_CONTENT_SIZE: u8 = 0b0000_1000;
const FLG_CONTENT_CHECKSUM: u8 = 0b0000_0100;
const FLG_DICTIONARY_ID: u8 = 0b0000_0001;

const BD_RESERVED_MASK: u8 = !BD_BLOCK_SIZE_MASK;
const BD_BLOCK_SIZE_MASK: u8 = 0b0111_0000;
const BD_BLOCK_SIZE_MASK_RSHIFT: u8 = 4;

const BLOCK_UNCOMPRESSED_SIZE_BIT: u32 = 0x8000_0000;

const LZ4F_MAGIC_NUMBER: u32 = 0x184D_2204;
pub(crate) const LZ4F_LEGACY_MAGIC_NUMBER: u32 = 0x184C_2102;
const LZ4F_SKIPPABLE_MAGIC_RANGE: std::ops::RangeInclusive<u32> = 0x184D_2A50..=0x184D_2A5F;

pub(crate) const MAGIC_NUMBER_SIZE: usize = 4;
pub(crate) const MIN_FRAME_INFO_SIZE: usize = 7;
pub(crate) const MAX_FRAME_INFO_SIZE: usize = 19;
pub(crate) const BLOCK_INFO_SIZE: usize = 4;

/// Maximum uncompressed block size for LZ4 frames.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
#[non_exhaustive]
pub enum BlockSize {
    /// Automatically choose a block size based on the first write call.
    #[default]
    Auto = 0,
    /// 64 KiB maximum block size.
    Max64KB = 4,
    /// 256 KiB maximum block size.
    Max256KB = 5,
    /// 1 MiB maximum block size.
    Max1MB = 6,
    /// 4 MiB maximum block size.
    Max4MB = 7,
    /// 8 MiB block size used only by the LZ4 legacy frame format.
    ///
    /// Cannot be constructed outside this crate because standard LZ4 frames
    /// have no descriptor encoding for 8 MiB blocks; returned by
    /// [`FrameInfo::block_size`] when decoding a legacy frame.
    #[non_exhaustive]
    Max8MB = 8,
}

impl BlockSize {
    /// Picks a block size based on the first write length.
    pub(crate) fn from_buf_length(buf_len: usize) -> Self {
        let mut blocksize = BlockSize::Max4MB;
        for candidate in [BlockSize::Max1MB, BlockSize::Max256KB, BlockSize::Max64KB] {
            if buf_len > candidate.get_size() {
                return blocksize;
            }
            blocksize = candidate;
        }
        BlockSize::Max64KB
    }

    /// Returns the concrete maximum block size in bytes, or `None` for
    /// [`BlockSize::Auto`].
    #[inline]
    pub const fn max_bytes(&self) -> Option<usize> {
        match self {
            BlockSize::Auto => None,
            BlockSize::Max64KB => Some(64 * 1024),
            BlockSize::Max256KB => Some(256 * 1024),
            BlockSize::Max1MB => Some(1024 * 1024),
            BlockSize::Max4MB => Some(4 * 1024 * 1024),
            BlockSize::Max8MB => Some(8 * 1024 * 1024),
        }
    }

    pub(crate) fn get_size(&self) -> usize {
        self.max_bytes()
            .expect("BlockSize::Auto must be resolved before querying size")
    }
}

/// Whether consecutive LZ4 frame blocks can reference prior blocks.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum BlockMode {
    /// Every block is compressed independently (default).
    #[default]
    Independent,
    /// Blocks may reference up to 64 KiB of prior decompressed blocks.
    ///
    /// Improves compression ratio on streams with small blocks.
    Linked,
}

/// Metadata describing an LZ4 frame header.
///
/// By default, [`FrameInfo::new`] enables xxHash32 content checksums,
/// independent blocks, and automatic block sizing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameInfo {
    content_size: Option<u64>,
    dict_id: Option<u32>,
    block_size: BlockSize,
    block_mode: BlockMode,
    block_checksums: bool,
    content_checksum: bool,
    legacy_frame: bool,
}

impl Default for FrameInfo {
    fn default() -> Self {
        Self {
            content_size: None,
            dict_id: None,
            block_size: BlockSize::Auto,
            block_mode: BlockMode::Independent,
            block_checksums: false,
            content_checksum: true,
            legacy_frame: false,
        }
    }
}

impl FrameInfo {
    /// Creates a new `FrameInfo` with safe defaults (content checksum enabled,
    /// independent blocks, automatic block sizing).
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the optional total uncompressed content size written in the frame header.
    pub fn with_content_size(mut self, content_size: Option<u64>) -> Self {
        self.content_size = content_size;
        self
    }

    /// Sets the maximum uncompressed block size.
    pub fn with_block_size(mut self, block_size: BlockSize) -> Self {
        self.block_size = block_size;
        self
    }

    /// Sets whether blocks are independent or linked.
    pub fn with_block_mode(mut self, block_mode: BlockMode) -> Self {
        self.block_mode = block_mode;
        self
    }

    /// Sets whether each data block carries a 4-byte xxHash32 checksum.
    pub fn with_block_checksums(mut self, block_checksums: bool) -> Self {
        self.block_checksums = block_checksums;
        self
    }

    /// Sets whether the frame carries a trailing 4-byte xxHash32 content checksum.
    pub fn with_content_checksum(mut self, content_checksum: bool) -> Self {
        self.content_checksum = content_checksum;
        self
    }

    /// Returns the declared total uncompressed size, if present.
    pub const fn content_size(&self) -> Option<u64> {
        self.content_size
    }

    /// Returns the dictionary ID, if present.
    pub const fn dict_id(&self) -> Option<u32> {
        self.dict_id
    }

    /// Returns the maximum block size for this frame.
    pub const fn block_size(&self) -> BlockSize {
        self.block_size
    }

    /// Returns the block linkage mode for this frame.
    pub const fn block_mode(&self) -> BlockMode {
        self.block_mode
    }

    /// Returns whether per-block xxHash32 checksums are enabled.
    pub const fn block_checksums(&self) -> bool {
        self.block_checksums
    }

    /// Returns whether the trailing xxHash32 content checksum is enabled.
    pub const fn content_checksum(&self) -> bool {
        self.content_checksum
    }

    /// Returns `true` if this frame uses the LZ4 legacy frame format (`0x184C2102`).
    pub const fn is_legacy_frame(&self) -> bool {
        self.legacy_frame
    }

    pub(crate) fn set_block_size(&mut self, block_size: BlockSize) {
        self.block_size = block_size;
    }

    pub(crate) fn read_size(input: &[u8]) -> Result<usize, Error> {
        let mut required = MIN_FRAME_INFO_SIZE;
        let magic_num = u32::from_le_bytes(input[0..4].try_into().unwrap());
        if magic_num == LZ4F_LEGACY_MAGIC_NUMBER {
            return Ok(MAGIC_NUMBER_SIZE);
        }

        if input.len() < required {
            return Ok(required);
        }

        if LZ4F_SKIPPABLE_MAGIC_RANGE.contains(&magic_num) {
            return Ok(8);
        }
        if magic_num != LZ4F_MAGIC_NUMBER {
            return Err(Error::WrongMagicNumber);
        }

        if input[4] & FLG_CONTENT_SIZE != 0 {
            required += 8;
        }
        if input[4] & FLG_DICTIONARY_ID != 0 {
            required += 4;
        }
        Ok(required)
    }

    pub(crate) fn write_size(&self) -> usize {
        let mut required = MIN_FRAME_INFO_SIZE;
        if self.content_size.is_some() {
            required += 8;
        }
        if self.dict_id.is_some() {
            required += 4;
        }
        required
    }

    pub(crate) fn write(&self, output: &mut [u8]) -> Result<usize, Error> {
        let block_size_code = match self.block_size {
            BlockSize::Max64KB => 4u8,
            BlockSize::Max256KB => 5u8,
            BlockSize::Max1MB => 6u8,
            BlockSize::Max4MB => 7u8,
            BlockSize::Auto => return Err(Error::UnsupportedBlocksize(0)),
            BlockSize::Max8MB => return Err(Error::UnsupportedBlocksize(8)),
        };

        let write_size = self.write_size();
        if output.len() < write_size {
            return Err(Error::IoError(io::ErrorKind::UnexpectedEof.into()));
        }
        let mut buffer = [0u8; MAX_FRAME_INFO_SIZE];
        assert!(write_size <= buffer.len());
        buffer[0..4].copy_from_slice(&LZ4F_MAGIC_NUMBER.to_le_bytes());
        buffer[4] = FLG_SUPPORTED_VERSION_BITS;
        if self.block_checksums {
            buffer[4] |= FLG_BLOCK_CHECKSUMS;
        }
        if self.content_checksum {
            buffer[4] |= FLG_CONTENT_CHECKSUM;
        }
        if self.block_mode == BlockMode::Independent {
            buffer[4] |= FLG_INDEPENDENT_BLOCKS;
        }
        buffer[5] = block_size_code << BD_BLOCK_SIZE_MASK_RSHIFT;

        let mut offset = 6;
        if let Some(size) = self.content_size {
            buffer[4] |= FLG_CONTENT_SIZE;
            buffer[offset..offset + 8].copy_from_slice(&size.to_le_bytes());
            offset += 8;
        }
        if let Some(dict_id) = self.dict_id {
            buffer[4] |= FLG_DICTIONARY_ID;
            buffer[offset..offset + 4].copy_from_slice(&dict_id.to_le_bytes());
            offset += 4;
        }

        let header_checksum = (XxHash32::oneshot(0, &buffer[4..offset]) >> 8) as u8;
        buffer[offset] = header_checksum;
        offset += 1;

        debug_assert_eq!(offset, write_size);
        output[..write_size].copy_from_slice(&buffer[..write_size]);
        Ok(write_size)
    }

    pub(crate) fn read(mut input: &[u8]) -> Result<FrameInfo, Error> {
        let original_input = input;

        let magic_num = {
            let mut buffer = [0u8; 4];
            input.read_exact(&mut buffer)?;
            u32::from_le_bytes(buffer)
        };
        if magic_num == LZ4F_LEGACY_MAGIC_NUMBER {
            return Ok(FrameInfo {
                content_size: None,
                dict_id: None,
                block_size: BlockSize::Max8MB,
                block_mode: BlockMode::Independent,
                block_checksums: false,
                content_checksum: false,
                legacy_frame: true,
            });
        }
        if LZ4F_SKIPPABLE_MAGIC_RANGE.contains(&magic_num) {
            let mut buffer = [0u8; 4];
            input.read_exact(&mut buffer)?;
            let user_data_len = u32::from_le_bytes(buffer);
            return Err(Error::SkippableFrame(user_data_len));
        }
        if magic_num != LZ4F_MAGIC_NUMBER {
            return Err(Error::WrongMagicNumber);
        }

        let [flg_byte, bd_byte] = {
            let mut buffer = [0u8, 0];
            input.read_exact(&mut buffer)?;
            buffer
        };

        if flg_byte & FLG_VERSION_MASK != FLG_SUPPORTED_VERSION_BITS {
            return Err(Error::UnsupportedVersion(flg_byte & FLG_VERSION_MASK));
        }

        if flg_byte & FLG_RESERVED_MASK != 0 || bd_byte & BD_RESERVED_MASK != 0 {
            return Err(Error::ReservedBitsSet);
        }

        let block_mode = if flg_byte & FLG_INDEPENDENT_BLOCKS != 0 {
            BlockMode::Independent
        } else {
            BlockMode::Linked
        };
        let content_checksum = flg_byte & FLG_CONTENT_CHECKSUM != 0;
        let block_checksums = flg_byte & FLG_BLOCK_CHECKSUMS != 0;

        let block_size = match (bd_byte & BD_BLOCK_SIZE_MASK) >> BD_BLOCK_SIZE_MASK_RSHIFT {
            i @ 0..=3 => return Err(Error::UnsupportedBlocksize(i)),
            4 => BlockSize::Max64KB,
            5 => BlockSize::Max256KB,
            6 => BlockSize::Max1MB,
            7 => BlockSize::Max4MB,
            _ => unreachable!(),
        };

        let mut content_size = None;
        if flg_byte & FLG_CONTENT_SIZE != 0 {
            let mut buffer = [0u8; 8];
            input.read_exact(&mut buffer)?;
            content_size = Some(u64::from_le_bytes(buffer));
        }

        let mut dict_id = None;
        if flg_byte & FLG_DICTIONARY_ID != 0 {
            let mut buffer = [0u8; 4];
            input.read_exact(&mut buffer)?;
            dict_id = Some(u32::from_le_bytes(buffer));
        }

        let expected_checksum = {
            let mut buffer = [0u8; 1];
            input.read_exact(&mut buffer)?;
            buffer[0]
        };
        let header_end = original_input.len() - input.len() - 1;
        let header_hash = (XxHash32::oneshot(0, &original_input[4..header_end]) >> 8) as u8;
        if header_hash != expected_checksum {
            return Err(Error::HeaderChecksumError);
        }

        Ok(FrameInfo {
            content_size,
            dict_id,
            block_size,
            block_mode,
            block_checksums,
            content_checksum,
            legacy_frame: false,
        })
    }
}

#[derive(Debug)]
pub(crate) enum BlockInfo {
    Compressed(u32),
    Uncompressed(u32),
    EndMark,
}

impl BlockInfo {
    pub(crate) fn read(mut input: &[u8]) -> Result<Self, Error> {
        let mut size_buffer = [0u8; 4];
        input.read_exact(&mut size_buffer)?;
        let size = u32::from_le_bytes(size_buffer);
        if size == 0 {
            Ok(BlockInfo::EndMark)
        } else if size & BLOCK_UNCOMPRESSED_SIZE_BIT != 0 {
            Ok(BlockInfo::Uncompressed(size & !BLOCK_UNCOMPRESSED_SIZE_BIT))
        } else {
            Ok(BlockInfo::Compressed(size))
        }
    }

    pub(crate) fn write(&self, mut output: &mut [u8]) -> Result<usize, Error> {
        let value = match self {
            BlockInfo::Compressed(len) if *len == 0 => return Err(Error::InvalidBlockInfo),
            BlockInfo::Compressed(len) | BlockInfo::Uncompressed(len)
                if *len & BLOCK_UNCOMPRESSED_SIZE_BIT != 0 =>
            {
                return Err(Error::InvalidBlockInfo);
            }
            BlockInfo::Compressed(len) => *len,
            BlockInfo::Uncompressed(len) => *len | BLOCK_UNCOMPRESSED_SIZE_BIT,
            BlockInfo::EndMark => 0,
        };
        output.write_all(&value.to_le_bytes())?;
        Ok(4)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_frames_read_back_as_max_8mb() {
        let frame_info = FrameInfo::read(&LZ4F_LEGACY_MAGIC_NUMBER.to_le_bytes()).unwrap();
        assert!(frame_info.is_legacy_frame());
        assert_eq!(frame_info.block_size(), BlockSize::Max8MB);
        assert_eq!(frame_info.block_size().get_size(), 8 * 1024 * 1024);

        // Passing a decoded legacy FrameInfo to write() must be rejected cleanly.
        let mut buf = [0u8; MAX_FRAME_INFO_SIZE];
        assert!(matches!(
            frame_info.write(&mut buf),
            Err(Error::UnsupportedBlocksize(8))
        ));
    }
}
