//! Win32 transport for the Parsec VDD adapter interface.
use super::{Command, Device};
use anyhow::{ensure, Result};
use std::{
    mem::size_of,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
};
use windows::{
    core::{Owned, GUID, PCWSTR},
    Win32::{
        Devices::DeviceAndDriverInstallation::*,
        Foundation::{
            ERROR_INSUFFICIENT_BUFFER, ERROR_IO_PENDING, GENERIC_READ, GENERIC_WRITE, HANDLE,
        },
        Storage::FileSystem::*,
        System::{Threading::CreateEventW, IO::*},
    },
};

const VDD_ADAPTER_GUID: GUID = GUID::from_u128(0x00b41627_04c4_429e_a26e_0265cf50c8fa);

pub(super) struct Adapter(OwnedHandle);

impl Adapter {
    pub(super) fn open() -> Result<Self> {
        // Owned<HDEVINFO> calls SetupDiDestroyDeviceInfoList, including on early returns.
        let list = unsafe {
            Owned::new(SetupDiGetClassDevsW(
                Some(&VDD_ADAPTER_GUID),
                PCWSTR::null(),
                None,
                DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
            )?)
        };
        let mut interface = SP_DEVICE_INTERFACE_DATA {
            cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
            ..Default::default()
        };
        let mut index = 0;
        loop {
            unsafe {
                SetupDiEnumDeviceInterfaces(*list, None, &VDD_ADAPTER_GUID, index, &mut interface)?;
            }
            if let Ok(adapter) = Self::open_interface(*list, &interface) {
                return Ok(adapter);
            }
            index += 1;
        }
    }

    fn open_interface(list: HDEVINFO, interface: &SP_DEVICE_INTERFACE_DATA) -> Result<Self> {
        let mut bytes = 0;
        let query = unsafe {
            SetupDiGetDeviceInterfaceDetailW(list, interface, None, 0, Some(&mut bytes), None)
        };
        let header = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
        ensure!(
            query.is_err_and(|e| e.code() == ERROR_INSUFFICIENT_BUFFER.to_hresult())
                && (header..=128 * 1024).contains(&bytes),
            "invalid VDD interface size"
        );
        // DWORD alignment for cbSize, variable-length WCHAR path, extra zero terminator.
        let mut buffer = vec![0u32; bytes.div_ceil(4) as usize + 1];
        let detail = buffer
            .as_mut_ptr()
            .cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
        unsafe {
            (*detail).cbSize = header;
            SetupDiGetDeviceInterfaceDetailW(list, interface, Some(detail), bytes, None, None)?;
            let path = PCWSTR((&raw const (*detail).DevicePath).cast());
            let handle = CreateFileW(
                path,
                (GENERIC_READ | GENERIC_WRITE).0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL
                    | FILE_FLAG_NO_BUFFERING
                    | FILE_FLAG_OVERLAPPED
                    | FILE_FLAG_WRITE_THROUGH,
                None,
            )?;
            Ok(Self(OwnedHandle::from_raw_handle(handle.0)))
        }
    }
}

impl Device for Adapter {
    fn ioctl(&mut self, command: Command) -> Result<u32> {
        let handle = HANDLE(self.0.as_raw_handle());
        let (code, input) = command.encode();
        let mut output = u32::MAX;
        let mut transferred = 0;
        // A dedicated manual-reset event and all I/O buffers live until completion.
        unsafe {
            let event = Owned::new(CreateEventW(None, true, false, PCWSTR::null())?);
            let mut operation = OVERLAPPED {
                hEvent: *event,
                ..Default::default()
            };
            let op = &raw mut operation;
            if let Err(e) = DeviceIoControl(
                handle,
                code,
                Some(input.as_ptr().cast()),
                input.len() as u32,
                Some((&raw mut output).cast()),
                size_of::<u32>() as u32,
                None,
                Some(op),
            ) {
                if e.code() != ERROR_IO_PENDING.to_hresult() {
                    return Err(e.into());
                }
            }
            if let Err(e) = GetOverlappedResultEx(handle, op, &mut transferred, 5000, false) {
                // Cancellation is asynchronous. Drain it before freeing the stack or
                // closing the event, even if completion raced CancelIoEx.
                let _ = CancelIoEx(handle, Some(op));
                if GetOverlappedResult(handle, op, &mut transferred, true).is_err() {
                    return Err(e.into());
                }
            }
        }
        if matches!(command, Command::Add | Command::Version) {
            ensure!(transferred == size_of::<u32>() as u32, "short VDD response");
        }
        Ok(output)
    }
}
