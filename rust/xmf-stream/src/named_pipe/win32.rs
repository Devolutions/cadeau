//! The Win32 calls that the standard library does not wrap. This is the only module with `unsafe` code.

use std::fs::File;
use std::io::{Error, Result};
use std::mem::{size_of, size_of_val};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr;

use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::Security::{
    AddAccessAllowedAce, CopySid, GetTokenInformation, InitializeAcl, InitializeSecurityDescriptor,
    SetSecurityDescriptorDacl, TokenUser, ACL, ACL_REVISION, SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR, TOKEN_QUERY,
    TOKEN_USER,
};
use windows_sys::Win32::Storage::FileSystem::{FILE_ALL_ACCESS, FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// Size of each of the two buffers of a pipe instance.
const BUFFER_SIZE: u32 = 8192;

/// `SECURITY_DESCRIPTOR_REVISION` in `winnt.h`.
const SECURITY_DESCRIPTOR_REVISION: u32 = 1;

/// Whether the pipe may already exist.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Creation {
    /// Fails if the pipe exists, whoever created it.
    FirstInstance,
    /// Adds an instance to a pipe that this process keeps open.
    AdditionalInstance,
}

/// An instance of a named pipe, for blocking byte streams in both directions.
///
/// The handle is private, because `connect` relies on how the pipe was created.
#[derive(Debug)]
pub(super) struct PipeInstance(OwnedHandle);

impl PipeInstance {
    /// Creates an instance of the pipe at `path`, that only the current user can open, and only from this computer.
    pub(super) fn create(path: &str, max_instances: u8, creation: Creation) -> Result<Self> {
        let path: Vec<u16> = path.encode_utf16().chain([0]).collect();
        let open_mode = match creation {
            Creation::FirstInstance => PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            Creation::AdditionalInstance => PIPE_ACCESS_DUPLEX,
        };

        let acl = Acl::with_full_access(&Sid::of_current_user()?)?;
        let mut descriptor = SECURITY_DESCRIPTOR::default();
        let descriptor_ptr = ptr::addr_of_mut!(descriptor).cast();
        // SAFETY: `descriptor_ptr` is valid for writing a security descriptor.
        check(unsafe { InitializeSecurityDescriptor(descriptor_ptr, SECURITY_DESCRIPTOR_REVISION) })?;
        // SAFETY: The descriptor and the access list are initialized. The descriptor keeps a pointer to the list, which
        // outlives it.
        check(unsafe { SetSecurityDescriptorDacl(descriptor_ptr, 1, acl.as_ptr(), 0) })?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: byte_size_of(&SECURITY_ATTRIBUTES::default()),
            lpSecurityDescriptor: descriptor_ptr,
            bInheritHandle: 0,
        };

        // SAFETY: `path` ends with a null character. It outlives the call, like the attributes and what they point to.
        let handle = unsafe {
            CreateNamedPipeW(
                path.as_ptr(),
                open_mode,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                u32::from(max_instances),
                BUFFER_SIZE,
                BUFFER_SIZE,
                0,
                &attributes,
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(Error::last_os_error());
        }

        // SAFETY: The call succeeded, so `handle` is open, and nothing else owns it. `CloseHandle` closes it.
        Ok(Self(unsafe { OwnedHandle::from_raw_handle(handle) }))
    }

    /// Waits for a client to connect.
    pub(super) fn connect(&self) -> Result<()> {
        // SAFETY: The handle is a pipe, open for the duration of the call. The overlapped structure may be null,
        // because `create` did not ask for overlapped operations.
        check(unsafe { ConnectNamedPipe(self.0.as_raw_handle(), ptr::null_mut()) })
    }
}

impl From<PipeInstance> for File {
    fn from(instance: PipeInstance) -> Self {
        Self::from(instance.0)
    }
}

/// A valid security identifier. The array has the maximum size of an identifier, and its alignment.
struct Sid([u32; Self::MAX_SIZE / 4]);

impl Sid {
    /// `SECURITY_MAX_SID_SIZE` in `winnt.h`.
    const MAX_SIZE: usize = 68;

    /// Returns the user that the process runs as.
    fn of_current_user() -> Result<Self> {
        let mut token = ptr::null_mut();
        // SAFETY: There is no precondition.
        let process = unsafe { GetCurrentProcess() };
        // SAFETY: `process` is a valid pseudo handle, and `token` is writable.
        check(unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) })?;
        // SAFETY: The call succeeded, so `token` is open, and nothing else owns it. `CloseHandle` closes it.
        let token = unsafe { OwnedHandle::from_raw_handle(token) };

        // Room for the structure and the largest identifier, which it points to.
        let mut information = [0u64; (size_of::<TOKEN_USER>() + Self::MAX_SIZE).div_ceil(8)];
        let mut written = 0;
        // SAFETY: The token is open for queries, and `information` is writable for the given size.
        check(unsafe {
            GetTokenInformation(
                token.as_raw_handle(),
                TokenUser,
                information.as_mut_ptr().cast(),
                byte_size_of(&information),
                &mut written,
            )
        })?;
        // SAFETY: The call succeeded, so `information` starts with a `TOKEN_USER`. An array of `u64` is aligned enough.
        let user = unsafe { information.as_ptr().cast::<TOKEN_USER>().read() };

        let mut sid = Self([0; Self::MAX_SIZE / 4]);
        // SAFETY: `sid` is writable for the given size. The source is a valid identifier in `information`.
        check(unsafe { CopySid(byte_size_of(&sid.0), sid.0.as_mut_ptr().cast(), user.User.Sid) })?;
        Ok(sid)
    }
}

/// A valid access list with room for one entry.
struct Acl([u32; 32]);

impl Acl {
    /// Gives full access to `user`, and none to the others.
    fn with_full_access(user: &Sid) -> Result<Self> {
        let mut acl = Self([0; 32]);
        let acl_ptr = acl.0.as_mut_ptr().cast();
        // SAFETY: `acl_ptr` is writable for the given size, and aligned for an access list.
        check(unsafe { InitializeAcl(acl_ptr, byte_size_of(&acl.0), ACL_REVISION) })?;
        // SAFETY: The list is initialized and knows its size, and `user` is a valid identifier.
        check(unsafe {
            AddAccessAllowedAce(
                acl_ptr,
                ACL_REVISION,
                FILE_ALL_ACCESS,
                user.0.as_ptr().cast_mut().cast(),
            )
        })?;
        Ok(acl)
    }

    fn as_ptr(&self) -> *const ACL {
        self.0.as_ptr().cast()
    }
}

/// Converts the result of a Win32 function that returns zero on failure.
fn check(result: i32) -> Result<()> {
    if result == 0 {
        return Err(Error::last_os_error());
    }
    Ok(())
}

fn byte_size_of<T>(value: &T) -> u32 {
    u32::try_from(size_of_val(value)).expect("small structure")
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};

    use windows_sys::Win32::Security::{
        EqualSid, GetAce, GetKernelObjectSecurity, GetSecurityDescriptorDacl, RevertToSelf, SecurityIdentification,
        TokenImpersonationLevel, ACCESS_ALLOWED_ACE, DACL_SECURITY_INFORMATION,
    };
    use windows_sys::Win32::System::Pipes::ImpersonateNamedPipeClient;
    use windows_sys::Win32::System::Threading::{GetCurrentThread, OpenThreadToken};

    use super::*;
    use crate::NamedPipe;

    #[test]
    fn the_server_cannot_act_as_the_client() {
        let name = format!("xmf-stream-identity-{}", std::process::id());
        let path = format!(r"\\.\pipe\{name}");
        let pipe = PipeInstance::create(&path, 1, Creation::FirstInstance).expect("unused name");
        let mut client = NamedPipe::connect_duplex(&name).expect("listener is ready");
        client.write_all(b"x").expect("open connection");
        let server = File::from(pipe);
        (&server).read_exact(&mut [0]).expect("open connection");

        // SAFETY: The handle is a connected pipe.
        check(unsafe { ImpersonateNamedPipeClient(server.as_raw_handle()) }).expect("identified client");
        let mut token = ptr::null_mut();
        // SAFETY: There is no precondition.
        let thread = unsafe { GetCurrentThread() };
        // SAFETY: `thread` is a valid pseudo handle, and `token` is writable.
        let is_open = check(unsafe { OpenThreadToken(thread, TOKEN_QUERY, 1, &mut token) });
        // SAFETY: There is no precondition.
        check(unsafe { RevertToSelf() }).expect("the thread was impersonating");
        is_open.expect("token of the client");
        // SAFETY: The call succeeded, so `token` is open, and nothing else owns it.
        let token = unsafe { OwnedHandle::from_raw_handle(token) };

        let (mut level, mut written) = (0, 0);
        // SAFETY: The token is open for queries, and `level` is writable for the given size.
        check(unsafe {
            GetTokenInformation(
                token.as_raw_handle(),
                TokenImpersonationLevel,
                ptr::addr_of_mut!(level).cast(),
                byte_size_of(&level),
                &mut written,
            )
        })
        .expect("impersonation level");
        assert_eq!(level, SecurityIdentification);
    }

    #[test]
    fn only_the_current_user_has_access() {
        let path = format!(r"\\.\pipe\xmf-stream-access-{}", std::process::id());
        let pipe = PipeInstance::create(&path, 2, Creation::FirstInstance).expect("unused name");
        check_access(&pipe);
        check_access(&PipeInstance::create(&path, 2, Creation::AdditionalInstance).expect("second instance"));
    }

    fn check_access(pipe: &PipeInstance) {
        let mut descriptor = [0u64; 64];
        let mut needed = 0;
        // SAFETY: The handle is open, and `descriptor` is writable for the given size.
        check(unsafe {
            GetKernelObjectSecurity(
                pipe.0.as_raw_handle(),
                DACL_SECURITY_INFORMATION,
                descriptor.as_mut_ptr().cast(),
                byte_size_of(&descriptor),
                &mut needed,
            )
        })
        .expect("security descriptor");

        let (mut is_present, mut is_defaulted) = (0, 0);
        let mut acl = ptr::null_mut();
        // SAFETY: The descriptor is valid, and the other arguments are writable.
        check(unsafe {
            GetSecurityDescriptorDacl(
                descriptor.as_mut_ptr().cast(),
                &mut is_present,
                &mut acl,
                &mut is_defaulted,
            )
        })
        .expect("access list");
        // A missing or null list would give access to everyone.
        assert!(is_present != 0 && !acl.is_null());
        // SAFETY: The list is in `descriptor`, and is valid.
        assert_eq!(unsafe { (*acl).AceCount }, 1);

        let mut entry = ptr::null_mut();
        // SAFETY: The list is valid, and `entry` is writable.
        check(unsafe { GetAce(acl, 0, &mut entry) }).expect("first entry");
        let entry = entry.cast::<ACCESS_ALLOWED_ACE>();
        // SAFETY: Entries of all types start with a header.
        assert_eq!(unsafe { (*entry).Header.AceType }, 0, "ACCESS_ALLOWED_ACE_TYPE");
        // SAFETY: The entry has the type checked above.
        assert_eq!(unsafe { (*entry).Mask }, FILE_ALL_ACCESS);

        let user = Sid::of_current_user().expect("current user");
        // SAFETY: The entry has the type checked above, and ends with an identifier.
        let entry_sid = unsafe { ptr::addr_of_mut!((*entry).SidStart) };
        // SAFETY: Both identifiers are valid.
        let is_equal = unsafe { EqualSid(entry_sid.cast(), user.0.as_ptr().cast_mut().cast()) };
        assert_ne!(is_equal, 0);
    }
}
