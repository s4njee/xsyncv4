//! NTSTATUS codes, and the one each failure becomes.

use xs_fs::{Error, Status};

pub type NtStatus = i32;

const fn code(value: u32) -> NtStatus {
    value as i32
}

pub const STATUS_SUCCESS: NtStatus = 0;
pub const STATUS_BUFFER_OVERFLOW: NtStatus = code(0x8000_0005);
pub const STATUS_INVALID_HANDLE: NtStatus = code(0xC000_0008);
pub const STATUS_INVALID_PARAMETER: NtStatus = code(0xC000_000D);
pub const STATUS_END_OF_FILE: NtStatus = code(0xC000_0011);
pub const STATUS_ACCESS_DENIED: NtStatus = code(0xC000_0022);
pub const STATUS_OBJECT_NAME_NOT_FOUND: NtStatus = code(0xC000_0034);
pub const STATUS_OBJECT_PATH_NOT_FOUND: NtStatus = code(0xC000_003A);
pub const STATUS_MEDIA_WRITE_PROTECTED: NtStatus = code(0xC000_00A2);
pub const STATUS_FILE_IS_A_DIRECTORY: NtStatus = code(0xC000_00BA);
pub const STATUS_NOT_SUPPORTED: NtStatus = code(0xC000_00BB);
pub const STATUS_UNEXPECTED_IO_ERROR: NtStatus = code(0xC000_00E9);
pub const STATUS_NOT_A_DIRECTORY: NtStatus = code(0xC000_0103);
pub const STATUS_TOO_MANY_OPENED_FILES: NtStatus = code(0xC000_011F);
pub const STATUS_NETWORK_UNREACHABLE: NtStatus = code(0xC000_023C);

/// The status for a failed call to the server. A lost connection is reported at once as
/// an unreachable network, so Explorer shows an error rather than waiting.
pub fn from_error(error: &Error) -> NtStatus {
    match error {
        Error::Remote { status, .. } => match status {
            Status::Ok | Status::More => STATUS_UNEXPECTED_IO_ERROR,
            Status::NotFound => STATUS_OBJECT_NAME_NOT_FOUND,
            Status::NotDir => STATUS_NOT_A_DIRECTORY,
            Status::IsDir => STATUS_FILE_IS_A_DIRECTORY,
            Status::Access => STATUS_ACCESS_DENIED,
            Status::BadHandle => STATUS_INVALID_HANDLE,
            Status::Invalid => STATUS_INVALID_PARAMETER,
            Status::Io => STATUS_UNEXPECTED_IO_ERROR,
            Status::TooMany => STATUS_TOO_MANY_OPENED_FILES,
            Status::Unsupported => STATUS_NOT_SUPPORTED,
        },
        Error::Closed(_) | Error::Io(_) => STATUS_NETWORK_UNREACHABLE,
        Error::Protocol(_) => STATUS_UNEXPECTED_IO_ERROR,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_failure_has_an_error_status() {
        for status in Status::ALL {
            let error = Error::Remote { status, message: String::new() };
            assert!(from_error(&error) < 0, "{status:?}");
        }
        assert_eq!(from_error(&Error::Remote { status: Status::NotFound, message: String::new() }), STATUS_OBJECT_NAME_NOT_FOUND);
        assert_eq!(from_error(&Error::Closed("gone".into())), STATUS_NETWORK_UNREACHABLE);
        assert_eq!(STATUS_MEDIA_WRITE_PROTECTED as u32, 0xC000_00A2);
        const { assert!(STATUS_BUFFER_OVERFLOW < 0, "a warning, still negative") };
    }
}
