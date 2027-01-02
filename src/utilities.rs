use image::ImageEncoder;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use windows::{
    core::{Interface, PCWSTR},
    Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
        IPersistFile,
    },
    Win32::UI::Shell::{IShellLinkW, ShellLink},
};

pub const FOLDERID_DOCUMENTS: windows::core::GUID =
    windows::core::GUID::from_u128(0xFDD39AD0_238F_46AF_ADB4_6C85480369C7);
pub const FOLDERID_DESKTOP: windows::core::GUID =
    windows::core::GUID::from_u128(0xB4BFCC3A_1B2C_4054_9020_85B7EE2BEB86);
pub const FOLDERID_DOWNLOADS: windows::core::GUID =
    windows::core::GUID::from_u128(0x374DE290_123F_4565_9164_39C4925E467B);
pub const FOLDERID_MUSIC: windows::core::GUID =
    windows::core::GUID::from_u128(0x4BD8D571_B4BA_4F07_856B_2D8D0E1C68E6);
pub const FOLDERID_PICTURES: windows::core::GUID =
    windows::core::GUID::from_u128(0x33E28130_4E1E_4676_835A_98395C3BC3BB);
pub const FOLDERID_VIDEOS: windows::core::GUID =
    windows::core::GUID::from_u128(0x18989B1D_99B5_455B_841C_AB7C74E4DDFC);
pub const FOLDERID_PROGRAMS: windows::core::GUID =
    windows::core::GUID::from_u128(0xA77F5D77_2E2B_44C3_A6A2_ABA601054A51);
pub const FOLDERID_COMMON_PROGRAMS: windows::core::GUID =
    windows::core::GUID::from_u128(0x0139D44E_6AFE_49F2_8690_3DAFCAE6FFB8);

const MAX_ICON_CACHE_ENTRIES: usize = 512;

struct IconLruCache {
    map: HashMap<String, Arc<Vec<u8>>>,
    order: VecDeque<String>,
}

impl IconLruCache {
    fn new() -> Self {
        Self {
            map: HashMap::with_capacity(128),
            order: VecDeque::with_capacity(128),
        }
    }

    fn get(&mut self, key: &str) -> Option<Arc<Vec<u8>>> {
        let val = self.map.get(key).cloned()?;
        // Touch recency for LRU eviction
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            self.order.remove(pos);
            self.order.push_back(key.to_string());
        }
        Some(val)
    }

    fn insert(&mut self, key: String, bytes: Arc<Vec<u8>>) {
        if self.map.contains_key(&key) {
            if let Some(pos) = self.order.iter().position(|k| k == &key) {
                self.order.remove(pos);
            }
            self.order.push_back(key.clone());
            self.map.insert(key, bytes);
            return;
        }
        while self.order.len() >= MAX_ICON_CACHE_ENTRIES {
            if let Some(oldest) = self.order.pop_front() {
                self.map.remove(&oldest);
            }
        }
        self.order.push_back(key.clone());
        self.map.insert(key, bytes);
    }

    fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
    }
}

static ICON_CACHE: OnceLock<Mutex<IconLruCache>> = OnceLock::new();
static KNOWN_FOLDER_SET: OnceLock<Vec<String>> = OnceLock::new();

fn known_folder_paths_lower() -> &'static [String] {
    KNOWN_FOLDER_SET.get_or_init(|| {
        let guids = [
            FOLDERID_DESKTOP,
            FOLDERID_DOCUMENTS,
            FOLDERID_DOWNLOADS,
            FOLDERID_MUSIC,
            FOLDERID_PICTURES,
            FOLDERID_VIDEOS,
        ];
        guids
            .iter()
            .filter_map(get_known_folder)
            .map(|p| {
                p.to_string_lossy()
                    .replace('/', "\\")
                    .trim_end_matches('\\')
                    .to_lowercase()
            })
            .collect()
    })
}

/// Clears the bounded in-memory PNG icon cache.
pub fn clear_icon_cache() {
    if let Some(cache) = ICON_CACHE.get() {
        let mut guard = match cache.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        guard.clear();
    }
}

pub fn get_known_folder(folder_id: &windows::core::GUID) -> Option<PathBuf> {
    use windows::Win32::UI::Shell::SHGetKnownFolderPath;
    unsafe {
        if let Ok(path_ptr) = SHGetKnownFolderPath(
            folder_id,
            windows::Win32::UI::Shell::KNOWN_FOLDER_FLAG(0),
            None,
        ) {
            let path_str = path_ptr.to_string().ok()?;
            windows::Win32::System::Com::CoTaskMemFree(Some(path_ptr.0 as *const _));
            Some(PathBuf::from(path_str))
        } else {
            None
        }
    }
}

/// Resolves a Windows shortcut (.lnk) file to its target path.
/// If resolution fails or the file is not a shortcut, returns None.
pub fn resolve_lnk(lnk_path: &Path) -> Option<PathBuf> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);

        let res = (|| -> windows::core::Result<PathBuf> {
            let shell_link: IShellLinkW =
                CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            let persist_file: IPersistFile = shell_link.cast()?;

            let wide_path: Vec<u16> = lnk_path
                .to_string_lossy()
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();

            persist_file.Load(
                PCWSTR(wide_path.as_ptr()),
                windows::Win32::System::Com::STGM(0),
            )?;

            let mut buffer = [0u16; 1024];
            shell_link.GetPath(&mut buffer, std::ptr::null_mut(), 0)?;

            let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
            let target = String::from_utf16_lossy(&buffer[..len]);
            Ok(PathBuf::from(target))
        })();

        res.ok().filter(|p| !p.as_os_str().is_empty())
    }
}

/// Expands environment variables in a string (e.g. "%USERPROFILE%\\Documents" -> "C:\\Users\\name\\Documents").
pub fn expand_env_vars(s: &str) -> String {
    let mut result = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '%' {
            let mut var_name = String::new();
            let mut found_end = false;
            while let Some(&next_c) = chars.peek() {
                if next_c == '%' {
                    chars.next();
                    found_end = true;
                    break;
                } else if let Some(nc) = chars.next() {
                    var_name.push(nc);
                }
            }
            if found_end {
                if let Ok(val) = std::env::var(&var_name) {
                    result.push_str(&val);
                } else {
                    result.push('%');
                    result.push_str(&var_name);
                    result.push('%');
                }
            } else {
                result.push('%');
                result.push_str(&var_name);
            }
        } else {
            result.push(c);
        }
    }
    result
}

/// Custom thread-safe Base64 encoder (keeps dependencies minimal)
pub fn to_base64(bytes: &[u8]) -> String {
    const CHARSET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut result = String::with_capacity((bytes.len() + 2) / 3 * 4);
    let mut i = 0;
    while i < bytes.len() {
        let b0 = bytes[i];
        let b1 = if i + 1 < bytes.len() { bytes[i + 1] } else { 0 };
        let b2 = if i + 2 < bytes.len() { bytes[i + 2] } else { 0 };

        let n = ((b0 as u32) << 16) | ((b1 as u32) << 8) | (b2 as u32);

        let c0 = CHARSET[((n >> 18) & 63) as usize] as char;
        let c1 = CHARSET[((n >> 12) & 63) as usize] as char;
        let c2 = CHARSET[((n >> 6) & 63) as usize] as char;
        let c3 = CHARSET[(n & 63) as usize] as char;

        result.push(c0);
        result.push(c1);
        if i + 1 < bytes.len() {
            result.push(c2);
        } else {
            result.push('=');
        }
        if i + 2 < bytes.len() {
            result.push(c3);
        } else {
            result.push('=');
        }
        i += 3;
    }
    result
}

/// Reads an image from disk and downscales it to max dimensions, returning PNG bytes.
pub fn generate_image_thumbnail_png(
    path: &str,
    max_width: u32,
    max_height: u32,
) -> Result<Vec<u8>, String> {
    let p = Path::new(path);
    if !p.exists() {
        return Err("File not found".to_string());
    }

    let meta = std::fs::metadata(p).map_err(|e| format!("Failed to read file metadata: {}", e))?;
    if meta.len() > 100 * 1024 * 1024 {
        return Err("File too large for preview (>100MB)".to_string());
    }

    // 1. Try decoding with Rust image crate first
    if let Ok(reader) = image::io::Reader::open(p) {
        if let Ok(reader) = reader.with_guessed_format() {
            if let Ok(img) = reader.decode() {
                let thumb = img.thumbnail(max_width, max_height);
                let (width, height) = (thumb.width(), thumb.height());
                let rgba = thumb.to_rgba8();

                let mut png_bytes = Vec::new();
                let encoder = image::codecs::png::PngEncoder::new(&mut png_bytes);
                if encoder
                    .write_image(&rgba, width, height, image::ColorType::Rgba8)
                    .is_ok()
                {
                    return Ok(png_bytes);
                }
            }
        }
    }

    // 2. Windows Shell native thumbnail extraction fallback (works for videos, PDFs, SVGs, etc.)
    #[cfg(target_os = "windows")]
    {
        if let Some(png_bytes) = extract_shell_item_thumbnail(path, max_width, max_height) {
            return Ok(png_bytes);
        }
    }

    Err("Failed to decode image thumbnail".to_string())
}

/// Reads an image from disk and downscales it to max dimensions, returning base64 PNG data.
pub fn generate_image_thumbnail_base64(
    path: &str,
    max_width: u32,
    max_height: u32,
) -> Result<String, String> {
    generate_image_thumbnail_png(path, max_width, max_height).map(|b| to_base64(&b))
}

/// Converts a Win32 HBITMAP (from IShellItemImageFactory) to straight-alpha RGBA PNG bytes.
/// Properly un-premultiplies PBGRA alpha to eliminate dark fringes around anti-aliased icons.
#[cfg(target_os = "windows")]
unsafe fn hbitmap_to_png(
    hbitmap: windows::Win32::Graphics::Gdi::HBITMAP,
    unpremultiply: bool,
) -> Option<Vec<u8>> {
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleDC, DeleteDC, GetDIBits, GetObjectW, BITMAP, BITMAPINFO, BITMAPINFOHEADER,
        DIB_RGB_COLORS, HGDIOBJ,
    };

    let mut bmp = BITMAP::default();
    let get_obj_res = GetObjectW(
        HGDIOBJ(hbitmap.0),
        std::mem::size_of::<BITMAP>() as i32,
        Some(&mut bmp as *mut _ as *mut _),
    );
    if get_obj_res <= 0 || bmp.bmWidth <= 0 || bmp.bmHeight <= 0 {
        return None;
    }

    let width = bmp.bmWidth;
    let height = bmp.bmHeight;
    let hdc = CreateCompatibleDC(None);
    if hdc.0 as usize == 0 {
        return None;
    }

    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: 0, // BI_RGB
            ..Default::default()
        },
        ..Default::default()
    };

    let mut buffer = vec![0u8; (width * height * 4) as usize];
    let get_bits_res = GetDIBits(
        hdc,
        hbitmap,
        0,
        height as u32,
        Some(buffer.as_mut_ptr() as *mut _),
        &mut bmi,
        DIB_RGB_COLORS,
    );
    let _ = DeleteDC(hdc);

    if get_bits_res <= 0 {
        return None;
    }

    let mut any_alpha = false;
    let mut any_rgb = false;
    for chunk in buffer.chunks_exact(4) {
        if chunk[3] != 0 {
            any_alpha = true;
            break;
        }
        if chunk[0] != 0 || chunk[1] != 0 || chunk[2] != 0 {
            any_rgb = true;
        }
    }

    // Convert BGRA -> straight RGBA (un-premultiplying alpha if needed)
    for chunk in buffer.chunks_exact_mut(4) {
        let b = chunk[0];
        let g = chunk[1];
        let r = chunk[2];
        let a = if !any_alpha && any_rgb { 255 } else { chunk[3] };

        if unpremultiply && a > 0 && a < 255 {
            let a16 = a as u16;
            chunk[0] = (((r as u16) * 255 + a16 / 2) / a16).min(255) as u8;
            chunk[1] = (((g as u16) * 255 + a16 / 2) / a16).min(255) as u8;
            chunk[2] = (((b as u16) * 255 + a16 / 2) / a16).min(255) as u8;
            chunk[3] = a;
        } else if a == 0 {
            chunk[0] = 0;
            chunk[1] = 0;
            chunk[2] = 0;
            chunk[3] = 0;
        } else {
            chunk[0] = r;
            chunk[1] = g;
            chunk[2] = b;
            chunk[3] = a;
        }
    }

    let mut png_bytes = Vec::new();
    let encoder = image::codecs::png::PngEncoder::new(&mut png_bytes);
    encoder
        .write_image(&buffer, width as u32, height as u32, image::ColorType::Rgba8)
        .ok()?;
    Some(png_bytes)
}

/// Converts a Win32 HICON into straight-alpha RGBA PNG bytes, properly reconstructing
/// 1-bit `hbmMask` transparency for legacy 24bpp/palette and monochrome icons.
#[cfg(target_os = "windows")]
unsafe fn hicon_to_png(hicon: windows::Win32::UI::WindowsAndMessaging::HICON) -> Option<Vec<u8>> {
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO,
        BITMAPINFOHEADER, DIB_RGB_COLORS, HGDIOBJ,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetIconInfo, ICONINFO};

    let mut icon_info = ICONINFO::default();
    if GetIconInfo(hicon, &mut icon_info).is_err() {
        return None;
    }

    let result = (|| -> Option<Vec<u8>> {
        let has_color = icon_info.hbmColor.0 as usize != 0;
        let has_mask = icon_info.hbmMask.0 as usize != 0;

        let target_hbm = if has_color {
            icon_info.hbmColor
        } else if has_mask {
            icon_info.hbmMask
        } else {
            return None;
        };

        let mut bmp = BITMAP::default();
        if GetObjectW(
            HGDIOBJ(target_hbm.0),
            std::mem::size_of::<BITMAP>() as i32,
            Some(&mut bmp as *mut _ as *mut _),
        ) <= 0
        {
            return None;
        }

        let width = bmp.bmWidth;
        let height = if has_color {
            bmp.bmHeight
        } else {
            bmp.bmHeight / 2
        };
        if width <= 0 || height <= 0 {
            return None;
        }

        let hdc = CreateCompatibleDC(None);
        if hdc.0 as usize == 0 {
            return None;
        }

        let make_bmi = |w: i32, h: i32| BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: 0,
                ..Default::default()
            },
            ..Default::default()
        };

        let pixel_count = (width * height) as usize;
        let mut rgba = vec![0u8; pixel_count * 4];

        if has_color {
            let mut bmi = make_bmi(width, height);
            let ok = GetDIBits(
                hdc,
                icon_info.hbmColor,
                0,
                height as u32,
                Some(rgba.as_mut_ptr() as *mut _),
                &mut bmi,
                DIB_RGB_COLORS,
            );
            if ok <= 0 {
                let _ = DeleteDC(hdc);
                return None;
            }

            let has_alpha = rgba.chunks_exact(4).any(|c| c[3] != 0);
            if !has_alpha && has_mask {
                // Legacy 24-bit/palette icon: transparency lives in hbmMask (0 = opaque, 255 = transparent)
                let mut mask_buf = vec![0u8; pixel_count * 4];
                let mut mask_bmi = make_bmi(width, height);
                let mask_ok = GetDIBits(
                    hdc,
                    icon_info.hbmMask,
                    0,
                    height as u32,
                    Some(mask_buf.as_mut_ptr() as *mut _),
                    &mut mask_bmi,
                    DIB_RGB_COLORS,
                );
                if mask_ok > 0 {
                    for (px, mpx) in rgba.chunks_exact_mut(4).zip(mask_buf.chunks_exact(4)) {
                        px.swap(0, 2);
                        let is_transparent = mpx[0] > 127;
                        px[3] = if is_transparent { 0 } else { 255 };
                    }
                } else {
                    for px in rgba.chunks_exact_mut(4) {
                        px.swap(0, 2);
                        px[3] = 255;
                    }
                }
            } else {
                for px in rgba.chunks_exact_mut(4) {
                    px.swap(0, 2);
                }
            }
        } else {
            // Monochrome icon: hbmMask holds stacked AND mask (top half) + XOR mask (bottom half)
            let mut full_mask = vec![0u8; (width * height * 2 * 4) as usize];
            let mut bmi = make_bmi(width, height * 2);
            let ok = GetDIBits(
                hdc,
                icon_info.hbmMask,
                0,
                (height * 2) as u32,
                Some(full_mask.as_mut_ptr() as *mut _),
                &mut bmi,
                DIB_RGB_COLORS,
            );
            if ok <= 0 {
                let _ = DeleteDC(hdc);
                return None;
            }
            let half = pixel_count * 4;
            let and_slice = &full_mask[..half];
            let xor_slice = &full_mask[half..];
            for i in 0..pixel_count {
                let and_white = and_slice[i * 4] > 127;
                let xor_white = xor_slice[i * 4] > 127;
                let base = i * 4;
                if and_white && !xor_white {
                    rgba[base..base + 4].copy_from_slice(&[0, 0, 0, 0]);
                } else if !and_white && !xor_white {
                    rgba[base..base + 4].copy_from_slice(&[20, 20, 20, 255]);
                } else {
                    rgba[base..base + 4].copy_from_slice(&[240, 240, 240, 255]);
                }
            }
        }

        let _ = DeleteDC(hdc);

        let mut png_bytes = Vec::new();
        let encoder = image::codecs::png::PngEncoder::new(&mut png_bytes);
        encoder
            .write_image(&rgba, width as u32, height as u32, image::ColorType::Rgba8)
            .ok()?;
        Some(png_bytes)
    })();

    if icon_info.hbmColor.0 as usize != 0 {
        let _ = DeleteObject(HGDIOBJ(icon_info.hbmColor.0));
    }
    if icon_info.hbmMask.0 as usize != 0 {
        let _ = DeleteObject(HGDIOBJ(icon_info.hbmMask.0));
    }

    result
}

/// Extracts a crisp high-DPI icon (default 96x96) via `IShellItemImageFactory::GetImage(SIIGBF_ICONONLY)`.
/// Works for `.exe`, `.lnk` (including MSI advertised & PWA shortcuts), UWP `shell:AppsFolder\...`,
/// custom Known Folders, and real files on disk.
#[cfg(target_os = "windows")]
pub fn extract_shell_icon_high_dpi(path: &str, size_px: u32) -> Option<Vec<u8>> {
    use windows::Win32::Foundation::SIZE;
    use windows::Win32::Graphics::Gdi::{DeleteObject, HGDIOBJ};
    use windows::Win32::UI::Shell::{
        IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY,
    };

    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);

        let wide_path: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        let item_factory: IShellItemImageFactory =
            SHCreateItemFromParsingName(PCWSTR(wide_path.as_ptr()), None).ok()?;

        let size = SIZE {
            cx: size_px as i32,
            cy: size_px as i32,
        };
        let hbitmap = item_factory
            .GetImage(size, SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK)
            .ok()?;

        let png = hbitmap_to_png(hbitmap, true);
        let _ = DeleteObject(HGDIOBJ(hbitmap.0));
        png
    }
}

/// Extracts a 48x48 (`SHIL_EXTRALARGE`) icon via Windows System Image List, falling back to `SHGFI_LARGEICON`.
/// Supports virtual attribute lookups (`use_file_attributes = true`) for extension & generic folder/app icons.
#[cfg(target_os = "windows")]
fn extract_shgfi_extralarge(
    target_path: &str,
    file_attributes: u32,
    use_file_attributes: bool,
) -> Option<Vec<u8>> {
    use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
    use windows::Win32::UI::Controls::{IImageList, ILD_TRANSPARENT};
    use windows::Win32::UI::Shell::{
        SHGetFileInfoW, SHGetImageList, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON,
        SHGFI_SYSICONINDEX, SHGFI_USEFILEATTRIBUTES, SHIL_EXTRALARGE,
    };
    use windows::Win32::UI::WindowsAndMessaging::DestroyIcon;

    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);

        let path_wide: Vec<u16> = target_path
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();

        // 1. Try 48x48 Extra-Large System Image List first (crisp on HiDPI)
        let mut shfi = SHFILEINFOW::default();
        let mut flags = SHGFI_SYSICONINDEX;
        if use_file_attributes {
            flags |= SHGFI_USEFILEATTRIBUTES;
        }
        let res = SHGetFileInfoW(
            PCWSTR(path_wide.as_ptr()),
            FILE_FLAGS_AND_ATTRIBUTES(file_attributes),
            Some(&mut shfi),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            flags,
        );
        if res != 0 {
            if let Ok(image_list) = SHGetImageList::<IImageList>(SHIL_EXTRALARGE as i32) {
                if let Ok(hicon) = image_list.GetIcon(shfi.iIcon, ILD_TRANSPARENT.0) {
                    if hicon.0 as usize != 0 {
                        let png = hicon_to_png(hicon);
                        let _ = DestroyIcon(hicon);
                        if png.is_some() {
                            return png;
                        }
                    }
                }
            }
        }

        // 2. Fallback to standard SHGFI_ICON | SHGFI_LARGEICON
        let mut shfi_fb = SHFILEINFOW::default();
        let mut fb_flags = SHGFI_ICON | SHGFI_LARGEICON;
        if use_file_attributes {
            fb_flags |= SHGFI_USEFILEATTRIBUTES;
        }
        let res_fb = SHGetFileInfoW(
            PCWSTR(path_wide.as_ptr()),
            FILE_FLAGS_AND_ATTRIBUTES(file_attributes),
            Some(&mut shfi_fb),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            fb_flags,
        );
        if res_fb == 0 || shfi_fb.hIcon.0 as usize == 0 {
            return None;
        }
        let png = hicon_to_png(shfi_fb.hIcon);
        let _ = DestroyIcon(shfi_fb.hIcon);
        png
    }
}

/// High-DPI Windows icon extractor for files, folders, and generic extensions.
pub fn extract_icon_to_png(path: &str, is_dir: bool, ext: &str) -> Option<Vec<u8>> {
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL};

        if is_dir {
            // Try real folder icon (preserves Known Folders & custom desktop.ini icons) first
            if !path.is_empty() && path != "folder" && Path::new(path).exists() {
                if let Some(png) = extract_shell_icon_high_dpi(path, 96) {
                    return Some(png);
                }
            }
            return extract_shgfi_extralarge(
                "C:\\kelp_generic_folder",
                FILE_ATTRIBUTE_DIRECTORY.0,
                true,
            );
        }

        let path_lower = path.to_ascii_lowercase();
        let is_unique_file = path_lower.ends_with(".exe")
            || path_lower.ends_with(".lnk")
            || path_lower.ends_with(".ico")
            || path_lower.ends_with(".url")
            || path_lower.starts_with("shell:");

        if is_unique_file {
            if let Some(png) = extract_shell_icon_high_dpi(path, 96) {
                return Some(png);
            }
            if !path_lower.starts_with("shell:") && Path::new(path).exists() {
                if let Some(png) = extract_shgfi_extralarge(path, FILE_ATTRIBUTE_NORMAL.0, false) {
                    return Some(png);
                }
            }
            return None;
        }

        // Standard file extension: prefer high-DPI icon by real path if it exists, else virtual dummy.<ext>
        if !ext.is_empty() {
            let dummy = format!("dummy.{}", ext.trim_start_matches('.'));
            if let Some(png) = extract_shgfi_extralarge(&dummy, FILE_ATTRIBUTE_NORMAL.0, true) {
                return Some(png);
            }
        }
        if !path.is_empty() && Path::new(path).exists() {
            if let Some(png) = extract_shell_icon_high_dpi(path, 96) {
                return Some(png);
            }
            return extract_shgfi_extralarge(path, FILE_ATTRIBUTE_NORMAL.0, false);
        }
        extract_shgfi_extralarge("dummy", FILE_ATTRIBUTE_NORMAL.0, true)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (path, is_dir, ext);
        None
    }
}

/// Extracts a generic 48x48 icon for a file extension without requiring the file to exist on disk.
pub fn extract_generic_extension_icon(ext: &str) -> Option<Vec<u8>> {
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL;
        let dummy = if ext.is_empty() {
            "dummy".to_string()
        } else {
            format!("dummy.{}", ext.trim_start_matches('.'))
        };
        extract_shgfi_extralarge(&dummy, FILE_ATTRIBUTE_NORMAL.0, true)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = ext;
        None
    }
}

/// Extracts a thumbnail image for any file supported by Windows Shell (images, videos, PDFs, docs, etc.)
pub fn extract_shell_item_thumbnail(path: &str, cx: u32, cy: u32) -> Option<Vec<u8>> {
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::Foundation::SIZE;
        use windows::Win32::Graphics::Gdi::{DeleteObject, HGDIOBJ};
        use windows::Win32::UI::Shell::{
            IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK,
        };

        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);

            let wide_path: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
            let item_factory: IShellItemImageFactory =
                SHCreateItemFromParsingName(PCWSTR(wide_path.as_ptr()), None).ok()?;

            let size = SIZE {
                cx: cx as i32,
                cy: cy as i32,
            };
            let hbitmap = item_factory.GetImage(size, SIIGBF_BIGGERSIZEOK).ok()?;

            let png = hbitmap_to_png(hbitmap, true);
            let _ = DeleteObject(HGDIOBJ(hbitmap.0));
            png
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (path, cx, cy);
        None
    }
}

/// Extracts the high-resolution application icon for a shell item (e.g. `shell:AppsFolder\...` UWP apps).
pub fn extract_shell_item_icon(path: &str) -> Option<Vec<u8>> {
    #[cfg(target_os = "windows")]
    {
        extract_shell_icon_high_dpi(path, 96)
            .or_else(|| extract_shell_item_thumbnail(path, 96, 96))
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = path;
        None
    }
}

fn is_custom_icon_folder(path_norm_lower: &str, raw_path: &str) -> bool {
    if known_folder_paths_lower()
        .iter()
        .any(|kf| kf == path_norm_lower)
    {
        return true;
    }
    // Check for custom folder desktop.ini (e.g. OneDrive, Google Drive, custom icon folders)
    let p = Path::new(raw_path);
    p.join("desktop.ini").exists()
}

/// Computes a collision-free, case-normalized cache key for an icon lookup.
fn compute_icon_cache_key(
    full_path: &str,
    file_type: crate::models::FileType,
    ext: &str,
) -> (String, bool) {
    let path_norm = full_path
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_lowercase();
    let is_dir = file_type == crate::models::FileType::Folder;

    if is_dir {
        if !path_norm.is_empty() && is_custom_icon_folder(&path_norm, full_path) {
            return (format!("folder:{}", path_norm), true);
        }
        return ("folder:default".to_string(), false);
    }

    let is_unique = path_norm.starts_with("shell:")
        || path_norm.ends_with(".exe")
        || path_norm.ends_with(".lnk")
        || path_norm.ends_with(".ico")
        || path_norm.ends_with(".url")
        || file_type == crate::models::FileType::Application;

    if is_unique {
        return (format!("item:{}", path_norm), true);
    }

    let ext_lower = ext.trim().trim_start_matches('.').to_lowercase();
    if ext_lower.is_empty() {
        ("ext:extless".to_string(), false)
    } else {
        (format!("ext:{}", ext_lower), false)
    }
}

/// Retrieves and caches raw PNG bytes for an icon in the bounded LRU cache.
/// Never permanently caches transient failures so temporarily locked/offline paths recover cleanly.
pub fn get_icon_png_bytes(
    full_path: &str,
    file_type: crate::models::FileType,
    ext: &str,
) -> Option<Arc<Vec<u8>>> {
    let cache = ICON_CACHE.get_or_init(|| Mutex::new(IconLruCache::new()));
    let (key, has_custom_folder_icon) = compute_icon_cache_key(full_path, file_type, ext);

    {
        let mut guard = match cache.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if let Some(hit) = guard.get(&key) {
            return Some(hit);
        }
    }

    let is_dir = file_type == crate::models::FileType::Folder;
    let path_lower = full_path.to_ascii_lowercase();
    let is_shell_app = path_lower.starts_with("shell:");
    let is_lnk = path_lower.ends_with(".lnk");

    let extracted = if is_dir {
        if has_custom_folder_icon {
            extract_icon_to_png(full_path, true, "")
                .or_else(|| extract_icon_to_png("folder", true, ""))
        } else {
            extract_icon_to_png("folder", true, "")
        }
    } else if is_shell_app {
        extract_shell_item_icon(full_path).or_else(|| extract_generic_extension_icon("exe"))
    } else if is_lnk {
        extract_icon_to_png(full_path, false, "").or_else(|| {
            resolve_lnk(Path::new(full_path))
                .and_then(|target| extract_icon_to_png(&target.to_string_lossy(), false, ""))
        })
    } else if path_lower.ends_with(".exe") {
        extract_icon_to_png(full_path, false, "").or_else(|| extract_generic_extension_icon("exe"))
    } else {
        extract_icon_to_png(full_path, false, ext)
    };

    let extracted = if extracted.is_none() && file_type == crate::models::FileType::Application {
        extract_generic_extension_icon("exe")
    } else {
        extracted
    };

    let png_bytes = extracted?;
    if png_bytes.is_empty() {
        return None;
    }

    let arc = Arc::new(png_bytes);
    {
        let mut guard = match cache.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        guard.insert(key, Arc::clone(&arc));
    }
    Some(arc)
}

/// Retrieves and caches file/folder icons in-memory as Base64 PNG strings.
pub fn get_icon_cached(metadata: &crate::models::FileMetadata) -> String {
    get_icon_png_bytes(&metadata.full_path, metadata.file_type, &metadata.extension)
        .map(|b| to_base64(&b))
        .unwrap_or_default()
}

/// Retrieves and caches an application icon from an executable file path (case-normalized key).
pub fn get_icon_from_exe_path(exe_path: &str) -> Option<String> {
    get_icon_png_bytes(exe_path, crate::models::FileType::Application, "exe")
        .map(|b| to_base64(&b))
}

/// Retrieves the current process memory working set size in bytes
pub fn get_memory_usage() -> usize {
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::System::ProcessStatus::{
            GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
        };
        use windows::Win32::System::Threading::GetCurrentProcess;
        unsafe {
            let mut counters = PROCESS_MEMORY_COUNTERS::default();
            let handle = GetCurrentProcess();
            if GetProcessMemoryInfo(
                handle,
                &mut counters,
                std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            )
            .is_ok()
            {
                counters.WorkingSetSize
            } else {
                0
            }
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        0
    }
}

/// Retrieves the writeable local AppData directory for storing configurations, databases, and logs.
pub fn get_app_data_dir() -> PathBuf {
    let base = if let Ok(local_appdata) = std::env::var("LOCALAPPDATA") {
        PathBuf::from(local_appdata)
    } else if let Ok(appdata) = std::env::var("APPDATA") {
        PathBuf::from(appdata)
    } else if let Ok(temp) = std::env::var("TEMP") {
        PathBuf::from(temp)
    } else {
        std::env::temp_dir()
    };
    let mut path = base;
    path.push("Kelp");
    if let Err(e) = std::fs::create_dir_all(&path) {
        eprintln!(
            "CRITICAL: Failed to create app data directory {:?}: {}",
            path, e
        );
    }
    path
}

/// Checks if a directory name is a known system, heavy cache, or legacy junction folder.
/// Intentionally keeps user-facing folders like `build`, `dist`, `out`, `bin`, `logs`, `env`, `vendor`
/// searchable so files inside project directories aren't unexpectedly hidden.
pub fn is_excluded_dir_name(name: &str) -> bool {
    let name_lower = name.to_lowercase();
    matches!(
        name_lower.as_str(),
        "node_modules"
            | ".git"
            | ".svn"
            | ".hg"
            | ".cargo"
            | ".rustup"
            | ".next"
            | ".nuxt"
            | ".svelte-kit"
            | ".parcel-cache"
            | ".turbo"
            | ".cache"
            | ".npm"
            | ".yarn"
            | ".pnpm-store"
            | ".nuget"
            | ".m2"
            | ".conda"
            | ".venv"
            | "venv"
            | "__pycache__"
            | "site-packages"
            | ".pytest_cache"
            | ".mypy_cache"
            | ".ruff_cache"
            | ".terraform"
            | ".gradle"
            | "gpucache"
            | "code cache"
            | "shadercache"
            | "crashdumps"
            | "$recycle.bin"
            | "system volume information"
            | "winsxs"
            | "npm-cache"
            | "recovery"
            | "perflogs"
            | "msocache"
            | "my music"
            | "my pictures"
            | "my videos"
            | "my documents"
            | "application data"
            | "local settings"
    )
}

/// Returns true if a filename is a known OS/editor junk file or temporary lock file.
pub fn is_junk_filename(name: &str) -> bool {
    let lower = name.to_lowercase();
    if lower.starts_with("~$")
        || lower.ends_with(".tmp")
        || lower.ends_with(".crdownload")
        || lower.ends_with(".part")
        || lower.ends_with(".partial")
        || lower.ends_with(".sys")
        || lower.ends_with(".mui")
        || lower.ends_with(".etl")
        || lower.ends_with(".evtx")
        || lower.ends_with(".blf")
        || lower.ends_with(".regtrans-ms")
    {
        return true;
    }
    matches!(
        lower.as_str(),
        "desktop.ini"
            | "thumbs.db"
            | "ehthumbs.db"
            | "ehthumbs_vista.db"
            | "ntuser.dat"
            | "iconcache.db"
            | "pagefile.sys"
            | "hiberfil.sys"
            | "swapfile.sys"
            | ".ds_store"
    )
}

/// Returns true if a Start Menu shortcut/file is uninstaller, help, readme, or web-link clutter.
pub fn is_junk_start_menu_entry(name: &str, full_path: &str) -> bool {
    let path_lower = full_path.replace('/', "\\").to_lowercase();
    let in_start_menu = path_lower.contains("\\start menu\\");
    let name_lower = name.trim().to_lowercase();

    // Always skip unins000.exe / uninstallers anywhere
    if name_lower.starts_with("unins0")
        || name_lower == "uninstall"
        || name_lower == "uninstall.exe"
        || name_lower.starts_with("uninstall ")
    {
        return true;
    }

    if !in_start_menu {
        return false;
    }

    let junk_prefixes = [
        "uninstall ",
        "remove ",
        "readme",
        "read me",
        "release notes",
        "changelog",
        "change log",
        "license",
        "eula",
        "visit ",
        "website",
        "web site",
        "documentation",
        "user manual",
        "manual",
        "on the web",
        "buy ",
        "register ",
        "bug report",
        "check for updates",
    ];
    if junk_prefixes.iter().any(|p| name_lower.starts_with(p)) {
        return true;
    }
    if name_lower.ends_with(" uninstall")
        || name_lower.ends_with(" uninstaller")
        || name_lower.ends_with(" on the web")
        || name_lower.ends_with(" website")
        || name_lower.ends_with(" help")
        || name_lower.ends_with(" documentation")
        || name_lower.ends_with(" release notes")
        || name_lower.ends_with(" readme")
    {
        return true;
    }

    false
}

/// Case-insensitive check for noisy Windows/developer path substrings.
fn has_excluded_path_segment(path_norm_lower: &str, include_appdata_temp: bool) -> bool {
    const EXCLUSIONS: &[&str] = &[
        "\\node_modules\\",
        "\\.git\\",
        "\\appdata\\roaming\\npm-cache",
        "\\appdata\\local\\packages\\",
        "\\appdata\\local\\microsoft\\windows\\",
        "\\appdata\\local\\crashdumps",
        "\\.cargo\\",
        "\\.rustup\\",
        "\\$recycle.bin",
        "\\system volume information",
        "\\local settings\\temporary internet files",
        "\\windows\\winsxs",
        "\\windows\\system32",
        "\\windows\\syswow64",
        "\\windows\\installer",
        "\\windows\\servicing",
        "\\documents\\my music",
        "\\documents\\my pictures",
        "\\documents\\my videos",
        "\\my documents",
        "\\application data",
        "\\local settings",
    ];
    if include_appdata_temp && path_norm_lower.contains("\\appdata\\local\\temp") {
        return true;
    }
    EXCLUSIONS.iter().any(|excl| path_norm_lower.contains(excl))
}

/// Checks if a path falls under any of the user-configured excluded paths.
pub fn is_path_in_user_exclusions(path_str: &str, excluded_paths: &[String]) -> bool {
    let path_norm = path_str.replace('/', "\\").to_lowercase();
    for excl in excluded_paths {
        if excl.is_empty() {
            continue;
        }
        let expanded = expand_env_vars(excl).replace('/', "\\").to_lowercase();
        let trimmed = expanded.trim_end_matches('\\');
        if path_norm == trimmed || path_norm.starts_with(&format!("{}\\", trimmed)) {
            return true;
        }
    }
    false
}

/// Returns true if an extension should be indexed under the current config.
fn is_extension_allowed(ext_lower: &str, config: &crate::config::AppConfig) -> bool {
    // Everything-style mode: index all user/project extensions except OS & compiler build noise
    if config.index_all_extensions
        || config.supported_extensions.iter().any(|e| e == "*")
    {
        return !matches!(
            ext_lower,
            "dll"
                | "sys"
                | "drv"
                | "ocx"
                | "mui"
                | "etl"
                | "evtx"
                | "pnf"
                | "cat"
                | "blf"
                | "rlib"
                | "rmeta"
                | "d"
                | "o"
                | "obj"
                | "pdb"
                | "ilk"
                | "exp"
                | "pyc"
                | "pyo"
                | "class"
                | "tsbuildinfo"
        );
    }
    if ext_lower.is_empty() {
        return config.supported_extensions.iter().any(|e| e.is_empty());
    }
    config
        .supported_extensions
        .iter()
        .any(|e| e.eq_ignore_ascii_case(ext_lower))
}

/// Returns true if `path` is a Rust Cargo `target` directory or lies inside one
/// (identified by a sibling `Cargo.toml` next to the `target` folder).
/// Used by both WalkDir pruning and FileWatcher so `cargo build` never floods SQLite/RAM.
pub fn is_inside_cargo_target(path: &Path) -> bool {
    let mut cur = Some(path);
    while let Some(p) = cur {
        if let Some(name) = p.file_name() {
            if name.eq_ignore_ascii_case("target") {
                if let Some(parent) = p.parent() {
                    if parent.join("Cargo.toml").exists() {
                        return true;
                    }
                }
            }
        }
        cur = p.parent();
    }
    false
}

/// Fast single-pass filter for WalkDir entry pruning.
/// When returning true for a directory, WalkDir will not descend into its children.
pub fn should_exclude_dir_entry(
    entry: &walkdir::DirEntry,
    config: &crate::config::AppConfig,
) -> bool {
    if entry.depth() == 0 {
        return false;
    }

    let file_name = entry.file_name().to_string_lossy();
    let is_dir = entry.file_type().is_dir();

    if is_dir && is_excluded_dir_name(&file_name) {
        return true;
    }

    let path = entry.path();
    let path_str = path.to_string_lossy();
    let path_norm_lower = path_str.replace('/', "\\").to_lowercase();

    if is_path_in_user_exclusions(&path_str, &config.excluded_paths) {
        return true;
    }

    // Prune Rust Cargo `target` build directory (when Cargo.toml is a sibling) so indexing
    // Rust project roots stays blazing fast without crawling 40k+ intermediate build artifacts.
    if is_dir
        && file_name.eq_ignore_ascii_case("target")
        && path
            .parent()
            .is_some_and(|p| p.join("Cargo.toml").exists())
    {
        return true;
    }

    // Prune AppData\Local\Temp when descending into it (without blocking explicit scans rooted inside Temp)
    if is_dir
        && file_name.eq_ignore_ascii_case("temp")
        && path_norm_lower.contains("appdata\\local")
    {
        return true;
    }

    if has_excluded_path_segment(&path_norm_lower, false) {
        return true;
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::MetadataExt;
        if let Ok(meta) = entry.metadata() {
            let attrs = meta.file_attributes();
            // 0x2 = HIDDEN, 0x4 = SYSTEM, 0x400 = REPARSE_POINT
            if is_dir {
                if (attrs & 0x400) != 0 || ((attrs & 0x2) != 0 && (attrs & 0x4) != 0) {
                    return true;
                }
            } else if (attrs & 0x4) != 0 {
                // Only exclude OS SYSTEM files; allow user hidden files unless junk filename
                return true;
            }
        } else {
            return true;
        }
    }

    if !is_dir {
        if is_junk_filename(&file_name) || is_junk_start_menu_entry(&file_name, &path_str) {
            return true;
        }
        let ext_str = path
            .extension()
            .map(|ext| ext.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        if !is_extension_allowed(&ext_str, config) {
            return true;
        }
    }

    false
}

/// Shared path exclusion logic for indexing and file watching against AppConfig.
/// Returns true if the path should be excluded.
pub fn should_exclude_path(path: &Path, config: &crate::config::AppConfig) -> bool {
    let path_str = path.to_string_lossy();
    let path_norm_lower = path_str.replace('/', "\\").to_lowercase();

    let file_name_str = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();

    if !file_name_str.is_empty() && is_excluded_dir_name(&file_name_str) {
        return true;
    }

    if is_path_in_user_exclusions(&path_str, &config.excluded_paths) {
        return true;
    }

    if has_excluded_path_segment(&path_norm_lower, true) {
        return true;
    }

    if is_inside_cargo_target(path) {
        return true;
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::MetadataExt;
        let sym_meta = match std::fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(_) => return true,
        };

        let attributes = sym_meta.file_attributes();
        let is_dir = sym_meta.is_dir();
        if is_dir {
            if (attributes & 0x400) != 0 || ((attributes & 0x2) != 0 && (attributes & 0x4) != 0) {
                return true;
            }
        } else {
            if (attributes & 0x4) != 0 {
                return true;
            }
            if is_junk_filename(&file_name_str)
                || is_junk_start_menu_entry(&file_name_str, &path_str)
            {
                return true;
            }
            let ext_str = path
                .extension()
                .map(|ext| ext.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            if !is_extension_allowed(&ext_str, config) {
                return true;
            }
        }
    }

    #[cfg(not(target_os = "windows"))]
    {
        if !path.is_dir() {
            if is_junk_filename(&file_name_str)
                || is_junk_start_menu_entry(&file_name_str, &path_str)
            {
                return true;
            }
            let ext_str = path
                .extension()
                .map(|ext| ext.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            if !is_extension_allowed(&ext_str, config) {
                return true;
            }
        }
    }

    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_app_data_dir_not_empty() {
        let dir = get_app_data_dir();
        assert!(!dir.as_os_str().is_empty());
        assert!(dir.to_string_lossy().ends_with("Kelp"));
    }

    #[test]
    fn test_junk_start_menu_and_filename_filters() {
        assert!(is_junk_filename("desktop.ini"));
        assert!(is_junk_filename("Thumbs.db"));
        assert!(is_junk_filename("~$Report.docx"));
        assert!(is_junk_filename("temp.tmp"));
        assert!(!is_junk_filename(".env"));
        assert!(!is_junk_filename(".gitignore"));
        assert!(!is_junk_filename("Report.pdf"));

        assert!(is_junk_start_menu_entry(
            "Uninstall Visual Studio Code",
            "C:\\ProgramData\\Microsoft\\Windows\\Start Menu\\Programs\\VSCode\\Uninstall Visual Studio Code.lnk"
        ));
        assert!(is_junk_start_menu_entry(
            "Readme",
            "C:\\ProgramData\\Microsoft\\Windows\\Start Menu\\Programs\\App\\Readme.txt"
        ));
        assert!(!is_junk_start_menu_entry(
            "Visual Studio Code",
            "C:\\ProgramData\\Microsoft\\Windows\\Start Menu\\Programs\\VSCode\\Visual Studio Code.lnk"
        ));
    }

    #[test]
    fn test_case_insensitive_path_exclusions() {
        let config = crate::config::AppConfig::default();
        assert!(should_exclude_path(
            Path::new("C:\\Users\\Me\\APPDATA\\LOCAL\\TEMP\\foo.txt"),
            &config
        ));
        assert!(should_exclude_path(
            Path::new("C:\\Projects\\App\\NODE_MODULES\\pkg\\index.js"),
            &config
        ));
    }

    #[test]
    fn test_cargo_target_smart_pruning() {
        let base = std::env::temp_dir().join("kelp_test_cargo_target_prune");
        let _ = std::fs::remove_dir_all(&base);

        // 1. Rust crate with Cargo.toml -> `target` should be pruned
        let rust_proj = base.join("rust_proj");
        let rust_target = rust_proj.join("target");
        std::fs::create_dir_all(&rust_target).unwrap();
        std::fs::write(rust_proj.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();

        // 2. Normal folder without Cargo.toml -> `target` should NOT be pruned
        let normal_proj = base.join("normal_proj");
        let normal_target = normal_proj.join("target");
        std::fs::create_dir_all(&normal_target).unwrap();

        let config = crate::config::AppConfig::default();
        let rust_target_entry = walkdir::WalkDir::new(&rust_proj)
            .min_depth(1)
            .max_depth(1)
            .into_iter()
            .filter_map(|e| e.ok())
            .find(|e| e.file_name() == "target")
            .unwrap();
        let normal_target_entry = walkdir::WalkDir::new(&normal_proj)
            .min_depth(1)
            .max_depth(1)
            .into_iter()
            .filter_map(|e| e.ok())
            .find(|e| e.file_name() == "target")
            .unwrap();
        assert!(should_exclude_dir_entry(&rust_target_entry, &config));
        assert!(!should_exclude_dir_entry(&normal_target_entry, &config));

        // 2b. Deep nested file inside Cargo target must be caught by is_inside_cargo_target (used by FileWatcher!)
        let nested_artifact = rust_target.join("release").join("build").join("fingerprint.json");
        std::fs::create_dir_all(nested_artifact.parent().unwrap()).unwrap();
        std::fs::write(&nested_artifact, "{}").unwrap();
        assert!(is_inside_cargo_target(&nested_artifact));
        assert!(should_exclude_path(&nested_artifact, &config));

        let normal_file = normal_target.join("notes.txt");
        std::fs::write(&normal_file, "keep").unwrap();
        assert!(!is_inside_cargo_target(&normal_file));

        // 3. Compiler intermediates blocked while source files remain allowed
        assert!(!is_extension_allowed("rlib", &config));
        assert!(!is_extension_allowed("pdb", &config));
        assert!(is_extension_allowed("rs", &config));
        assert!(is_extension_allowed("tsx", &config));

        let _ = std::fs::remove_dir_all(&base);
    }
}
