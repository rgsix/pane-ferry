//! Best-effort artwork for the validated local catalogs. Only the icon worker
//! calls foreign window procedures or Shell icon providers.
use super::{hwnd, validate, Target};
use crate::icon::{apply_mask, encode, IconCache, MAX_EDGE, MAX_INPUT};
use std::{
    mem::size_of,
    sync::{mpsc, LazyLock, Mutex},
    time::Duration,
};
use windows::{
    core::{Owned, HSTRING, PCWSTR},
    Win32::{
        Foundation::{HWND, LPARAM, SIZE, WPARAM},
        Graphics::Gdi::*,
        Storage::FileSystem::GetDriveTypeW,
        System::{
            Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED},
            WindowsProgramming::{DRIVE_FIXED, DRIVE_RAMDISK, DRIVE_REMOVABLE},
        },
        UI::{Shell::*, WindowsAndMessaging::*},
    },
};

pub(super) enum Source {
    Executable(String),
    Package(String),
    Window(Target, String),
}

// Keep enough space for one full app list and one full window list. Window
// overrides have their own keys so a WM_GETICON result cannot replace app art.
static CACHE: LazyLock<Mutex<IconCache>> = LazyLock::new(|| Mutex::new(IconCache::new(512 + 128)));
type Batch = (Vec<(String, Source)>, mpsc::Sender<()>);
static WORKER: LazyLock<Option<mpsc::SyncSender<Batch>>> = LazyLock::new(|| {
    let (tx, rx) = mpsc::sync_channel::<Batch>(1);
    std::thread::Builder::new()
        .name("paneferry.icons".into())
        .spawn(move || {
            if unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_err() {
                return;
            }
            for (jobs, done) in rx {
                for (key, source) in jobs {
                    if CACHE.lock().unwrap().get(&key).is_some() {
                        continue;
                    }
                    let icon = source.extract();
                    CACHE.lock().unwrap().insert(key, icon);
                }
                let _ = done.send(());
            }
            unsafe { CoUninitialize() };
        })
        .ok()?;
    Some(tx)
});

pub(super) fn populate<'a>(rows: impl Iterator<Item = (String, Source, &'a mut Option<String>)>) {
    let mut missing = Vec::new();
    let mut jobs = Vec::new();
    {
        let mut cache = CACHE.lock().unwrap();
        for (key, source, slot) in rows {
            if let Some(icon) = cache.get(&key) {
                *slot = icon;
            } else {
                jobs.push((key.clone(), source));
                missing.push((key, slot));
            }
        }
    }
    if jobs.is_empty() {
        return;
    }
    // One bounded queue and a single deadline per listing, even if many apps
    // hang or a third-party Shell provider never returns. Late results warm the cache.
    let (tx, rx) = mpsc::channel();
    if WORKER
        .as_ref()
        .is_some_and(|w| w.try_send((jobs, tx)).is_ok())
    {
        let _ = rx.recv_timeout(Duration::from_millis(500));
    }
    let mut cache = CACHE.lock().unwrap();
    for (key, slot) in missing {
        *slot = cache.get(&key).flatten();
    }
}

impl Source {
    fn extract(&self) -> Option<String> {
        unsafe {
            match self {
                Self::Executable(path) => executable_icon(path),
                Self::Package(id) => {
                    // Only an AUMID from AppsFolder, never an arbitrary thumbnail
                    // path. Let the Shell select the installed package's logo.
                    let item: IShellItemImageFactory = SHCreateItemFromParsingName(
                        &HSTRING::from(format!(r"shell:AppsFolder\{id}")),
                        None,
                    )
                    .ok()?;
                    let edge = MAX_EDGE as i32;
                    let image = Owned::new(
                        item.GetImage(SIZE { cx: edge, cy: edge }, SIIGBF_ICONONLY)
                            .ok()?,
                    );
                    let (w, h, bgra) = bitmap(*image)?;
                    encode(w, h, &bgra)
                }
                Self::Window(target, path) => {
                    // The HWND may have been recycled while the batch was queued.
                    validate(target).ok()?;
                    window_icon(hwnd(target))
                        .or_else(|| CACHE.lock().unwrap().get(&target.application_key).flatten())
                        .or_else(|| executable_icon(path))
                }
            }
        }
    }
}

unsafe fn window_icon(window: HWND) -> Option<String> {
    for kind in [ICON_BIG, ICON_SMALL2] {
        let mut reply = 0;
        if SendMessageTimeoutW(
            window,
            WM_GETICON,
            WPARAM(kind as usize),
            LPARAM(0),
            SMTO_ABORTIFHUNG | SMTO_BLOCK | SMTO_ERRORONEXIT,
            100,
            Some(&mut reply),
        )
        .0 == 0
        {
            break;
        }
        if let Some(png) = from_icon(HICON(reply as *mut _)) {
            return Some(png);
        }
    }
    from_icon(HICON(GetClassLongPtrW(window, GCLP_HICON) as *mut _))
}

unsafe fn executable_icon(path: &str) -> Option<String> {
    // Reject UNC/device names and mapped network drives before calling the Shell.
    let path = path.strip_prefix(r"\\?\").unwrap_or(path);
    let bytes = path.as_bytes();
    if bytes.len() < 4
        || !bytes[0].is_ascii_alphabetic()
        || &bytes[1..3] != b":\\"
        || path.contains('\0')
        || !path.to_ascii_lowercase().ends_with(".exe")
    {
        return None;
    }
    let drive = [u16::from(bytes[0]), b':' as u16, b'\\' as u16, 0];
    if !matches!(
        GetDriveTypeW(PCWSTR(drive.as_ptr())),
        DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_RAMDISK
    ) {
        return None;
    }
    let mut info = SHFILEINFOW::default();
    if SHGetFileInfoW(
        &HSTRING::from(path),
        Default::default(),
        Some(&mut info),
        size_of::<SHFILEINFOW>() as u32,
        SHGFI_ICON | SHGFI_LARGEICON,
    ) == 0
    {
        return None;
    }
    // The Shell transfers ownership (DestroyIcon). WM_GETICON and class icons
    // are borrowed and must never be destroyed by the publisher.
    let icon = Owned::new(info.hIcon);
    from_icon(*icon)
}

unsafe fn from_icon(icon: HICON) -> Option<String> {
    if icon.is_invalid() {
        return None;
    }
    let mut info = ICONINFO::default();
    GetIconInfo(icon, &mut info).ok()?;
    // GetIconInfo creates both bitmaps. Owned<HBITMAP> calls DeleteObject on
    // every exit path, including malformed input and failed GDI conversions.
    let color = Owned::new(info.hbmColor);
    let mask = Owned::new(info.hbmMask);
    if color.is_invalid() {
        // A monochrome icon stacks its AND mask above the XOR image.
        let (w, h, mut pixels) = bitmap(*mask)?;
        if !h.is_multiple_of(2) {
            return None;
        }
        let (and, xor) = pixels.split_at_mut(w * h * 2);
        apply_mask(xor, and)?;
        return encode(w, h / 2, xor);
    }
    let (w, h, mut pixels) = bitmap(*color)?;
    if pixels.chunks_exact(4).all(|p| p[3] == 0) {
        let (mw, mh, mask) = bitmap(*mask)?;
        if (mw, mh) != (w, h) {
            return None;
        }
        apply_mask(&mut pixels, &mask)?;
    }
    encode(w, h, &pixels)
}

unsafe fn bitmap(handle: HBITMAP) -> Option<(usize, usize, Vec<u8>)> {
    let mut object = BITMAP::default();
    let len = size_of::<BITMAP>() as i32;
    if handle.is_invalid()
        || GetObjectW(
            handle.into(),
            len,
            Some((&mut object as *mut BITMAP).cast()),
        ) != len
    {
        return None;
    }
    let (w, h) = (object.bmWidth as usize, object.bmHeight as usize);
    if !(1..=MAX_INPUT).contains(&w) || !(1..=2 * MAX_INPUT).contains(&h) {
        return None;
    }
    let mut info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: -(h as i32), // top-down, tightly packed BGRA
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut pixels = vec![0u8; w * h * 4];
    let dc = CreateCompatibleDC(None);
    if dc.is_invalid() {
        return None;
    }
    let rows = GetDIBits(
        dc,
        handle,
        0,
        h as u32,
        Some(pixels.as_mut_ptr().cast()),
        &mut info,
        DIB_RGB_COLORS,
    );
    let _ = DeleteDC(dc);
    if rows != h as i32 {
        return None;
    }
    // The high byte of converted RGB bitmaps is reserved. For legacy icons
    // always obtain opacity from the original AND mask.
    if object.bmBitsPixel < 32 {
        for pixel in pixels.chunks_exact_mut(4) {
            pixel[3] = 0;
        }
    }
    Some((w, h, pixels))
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Threading::{
        GetCurrentProcess, GetGuiResources, GR_GDIOBJECTS, GR_USEROBJECTS,
    };

    #[test]
    #[ignore = "uses Windows stock icons and process-wide GUI handle counts; run in isolation"]
    fn repeated_extraction_preserves_shared_icons_and_releases_gdi_handles() {
        unsafe {
            let shared = LoadIconW(None, IDI_INFORMATION).unwrap();
            let expected = from_icon(shared).unwrap();
            let counts = || {
                [GR_GDIOBJECTS, GR_USEROBJECTS]
                    .map(|kind| GetGuiResources(GetCurrentProcess(), kind))
            };
            let before = counts();
            for _ in 0..64 {
                let owned = Owned::new(CopyIcon(shared).unwrap());
                assert_eq!(from_icon(*owned).as_ref(), Some(&expected));
            }
            assert_eq!(from_icon(shared).as_ref(), Some(&expected));
            assert_eq!(counts(), before);
        }
    }
}
