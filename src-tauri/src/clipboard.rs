//! Clipboard operations for copy/cut/paste of files.
//!
//! This module provides cross-platform clipboard integration:
//! - macOS: Uses NSPasteboard with NSFilenamesPboardType
//! - Windows: Uses CF_HDROP with Preferred DropEffect for cut/copy intent
//! - Linux: Uses x-special/gnome-copied-files format

use chrono::{DateTime, SubsecRound, Utc};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use crate::fs_utils::allocate_unique_path;

/// Information about clipboard contents
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipboardInfo {
    pub has_files: bool,
    pub has_image: bool,
    pub file_paths: Vec<String>,
    /// Whether the clipboard contains a "cut" operation (move intent)
    pub is_cut: bool,
}

/// The clipboard as `clipboard_get_contents` reports it: what the OS clipboard holds, and what
/// Marlin knows of it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipboardContents {
    #[serde(flatten)]
    pub info: ClipboardInfo,
    /// The items of Marlin's own cut, while the clipboard still holds that cut. Empty otherwise.
    pub cut_items: Vec<CutItem>,
}

/// A remote item's size and modified time, read just before its copy was downloaded.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Stamp {
    pub size: u64,
    pub modified: DateTime<Utc>,
    /// The item's modified time falls in or after the second its copy began downloading. Such a
    /// stamp cannot vouch that the item is unchanged, so a paste keeps the item.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub racy: bool,
}

impl Stamp {
    /// The stamp of an item read when its download began at `started`. A server keeps whole
    /// seconds, so a change within that second can keep both the size and the time.
    pub fn new(size: u64, modified: DateTime<Utc>, started: DateTime<Utc>) -> Self {
        Self {
            size,
            modified,
            racy: modified >= started.trunc_subsecs(0),
        }
    }

    /// Whether an item with this size and modified time is the one the stamp was taken of.
    pub fn matches(&self, size: u64, modified: DateTime<Utc>) -> bool {
        !self.racy && self.size == size && self.modified == modified
    }
}

/// One item of Marlin's cut, as `clipboard_get_contents` reports it: its address, and for a remote
/// item its stamp. A paste hands the stamp back to `delete_cut_original`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CutItem {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stamp: Option<Stamp>,
}

/// One path Marlin wrote to the clipboard, and the item it stands for. A remote item is written as
/// a local temp copy, so the two differ.
pub struct Written {
    pub path: String,
    pub item: CutItem,
}

/// One for the whole app, so a paste in any window finds the items of a cut made in another.
static CUT: Mutex<Option<Vec<Written>>> = Mutex::new(None);

/// Result of a paste operation
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PasteResult {
    pub pasted_paths: Vec<String>,
    /// The pasted paths of moved items that also stayed in their source, whole or in part, because they are or hold Google Drive link files (decision 0009, choice 8). Their move has no undo.
    pub kept_paths: Vec<String>,
    /// How many Google Drive link files the moves copied and kept in their source.
    pub links_kept: usize,
    pub skipped_count: usize,
    pub error_message: Option<String>,
    pub cancelled: bool,
}

/// Result of pasting an image
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PasteImageResult {
    pub path: String,
}

// ============================================================================
// macOS Implementation
// ============================================================================
#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use objc2::class;
    use objc2::msg_send;
    use objc2::rc::{autoreleasepool, Retained};
    use objc2::runtime::AnyObject;
    use objc2_app_kit::NSPasteboard;
    use objc2_foundation::{NSArray, NSString};

    /// The pasteboard the app copies files to and pastes them from. The test build keeps one of
    /// its own, so a test never replaces what the developer copied, and two test runs at once
    /// never read each other's copy.
    fn file_pasteboard() -> Retained<NSPasteboard> {
        if cfg!(feature = "app-test") {
            let name = format!("marlin-app-test-{}", std::process::id());
            NSPasteboard::pasteboardWithName(&NSString::from_str(&name))
        } else {
            NSPasteboard::generalPasteboard()
        }
    }

    /// Copy file paths to the system clipboard (macOS)
    pub fn copy_to_clipboard(paths: &[String], is_cut: bool) -> Result<(), String> {
        if paths.is_empty() {
            return Err("No paths provided".into());
        }

        autoreleasepool(|_| {
            let pb = file_pasteboard();

            // Clear existing contents
            pb.clearContents();

            // Declare types
            let nsfilenames_type = NSString::from_str("NSFilenamesPboardType");
            let types_array = NSArray::from_retained_slice(&[nsfilenames_type.clone()]);
            let _ = unsafe { pb.declareTypes_owner(&types_array, None) };

            // Create NSArray of file paths
            let path_strings: Vec<_> = paths.iter().map(|path| NSString::from_str(path)).collect();
            let paths_array = NSArray::from_retained_slice(&path_strings);
            let paths_any: &AnyObject =
                unsafe { &*(paths_array.as_ref() as *const _ as *const AnyObject) };

            // Set the paths on the pasteboard
            let success = unsafe { pb.setPropertyList_forType(paths_any, &nsfilenames_type) };
            if !success {
                return Err("Failed to set file paths on pasteboard".into());
            }

            // For cut operations, we also set a custom type to indicate cut intent
            // macOS Finder uses "com.apple.pasteboard.promised-file-content-type" for some operations
            // but we'll use a simple marker that we can detect later
            if is_cut {
                let cut_type = NSString::from_str("com.marlin.cut-operation");
                let types_with_cut =
                    NSArray::from_retained_slice(&[nsfilenames_type.clone(), cut_type.clone()]);
                let _ = unsafe { pb.declareTypes_owner(&types_with_cut, None) };
                let _ = unsafe { pb.setPropertyList_forType(paths_any, &nsfilenames_type) };
                let marker = NSString::from_str("1");
                let _ = pb.setString_forType(&marker, &cut_type);
            }

            Ok(())
        })
    }

    /// Get clipboard contents information (macOS)
    pub fn get_clipboard_contents() -> Result<ClipboardInfo, String> {
        autoreleasepool(|_| unsafe {
            let pb = file_pasteboard();

            // Check for files
            let nsfilenames_type = NSString::from_str("NSFilenamesPboardType");
            let file_paths_obj = pb.propertyListForType(&nsfilenames_type);

            let mut file_paths = Vec::new();
            let has_files = file_paths_obj.is_some();

            if let Some(file_paths_obj) = file_paths_obj.as_ref() {
                let count: usize = msg_send![&*file_paths_obj, count];
                for i in 0..count {
                    let path_obj: *mut AnyObject = msg_send![&*file_paths_obj, objectAtIndex: i];
                    if !path_obj.is_null() {
                        let path_cstr: *const i8 = msg_send![path_obj, UTF8String];
                        if !path_cstr.is_null() {
                            let path = std::ffi::CStr::from_ptr(path_cstr)
                                .to_string_lossy()
                                .into_owned();
                            file_paths.push(path);
                        }
                    }
                }
            }

            // Check for cut marker
            let cut_type = NSString::from_str("com.marlin.cut-operation");
            let cut_marker = pb.stringForType(&cut_type);
            let is_cut = cut_marker.is_some();

            // Check for image data
            let tiff_type = NSString::from_str("public.tiff");
            let png_type = NSString::from_str("public.png");
            let tiff_data = pb.dataForType(&tiff_type);
            let png_data = pb.dataForType(&png_type);
            let has_image = tiff_data.is_some() || png_data.is_some();

            Ok(ClipboardInfo {
                has_files,
                has_image,
                file_paths,
                is_cut,
            })
        })
    }

    /// Clear the clipboard (macOS)
    pub fn clear_clipboard() -> Result<(), String> {
        autoreleasepool(|_| {
            file_pasteboard().clearContents();
        });
        Ok(())
    }

    /// Get image data from clipboard as PNG bytes (macOS)
    pub fn get_clipboard_image() -> Result<Vec<u8>, String> {
        autoreleasepool(|_| unsafe {
            let pb = file_pasteboard();

            // Try PNG first, then TIFF
            let png_type = NSString::from_str("public.png");
            let png_data = pb.dataForType(&png_type);

            if let Some(png_data) = png_data {
                let length: usize = msg_send![&*png_data, length];
                let bytes: *const u8 = msg_send![&*png_data, bytes];
                if !bytes.is_null() && length > 0 {
                    let slice = std::slice::from_raw_parts(bytes, length);
                    return Ok(slice.to_vec());
                }
            }

            // Try TIFF and convert to PNG
            let tiff_type = NSString::from_str("public.tiff");
            let tiff_data = pb.dataForType(&tiff_type);

            if let Some(tiff_data) = tiff_data {
                // Create NSImage from TIFF data
                // Note: alloc returns +1 retained, initWithData consumes that and returns +1
                // The object is autoreleased within this pool, which is fine since we extract
                // the bytes before the pool drains.
                let ns_image: *mut AnyObject = msg_send![class!(NSImage), alloc];
                if ns_image.is_null() {
                    return Err("Failed to allocate NSImage".into());
                }
                let ns_image: *mut AnyObject = msg_send![ns_image, initWithData: &*tiff_data];

                if !ns_image.is_null() {
                    // Get PNG representation
                    let tiff_rep: *mut AnyObject = msg_send![ns_image, TIFFRepresentation];
                    if !tiff_rep.is_null() {
                        let bitmap_rep: *mut AnyObject =
                            msg_send![class!(NSBitmapImageRep), imageRepWithData: tiff_rep];
                        if !bitmap_rep.is_null() {
                            let png_type_num: u64 = 4; // NSBitmapImageFileTypePNG
                            let props: *mut AnyObject = msg_send![class!(NSDictionary), dictionary];
                            let png_data: *mut AnyObject = msg_send![
                                bitmap_rep,
                                representationUsingType: png_type_num,
                                properties: props
                            ];

                            if !png_data.is_null() {
                                let length: usize = msg_send![png_data, length];
                                let bytes: *const u8 = msg_send![png_data, bytes];
                                if !bytes.is_null() && length > 0 {
                                    let slice = std::slice::from_raw_parts(bytes, length);
                                    return Ok(slice.to_vec());
                                }
                            }
                        }
                    }
                }
            }

            Err("No image data in clipboard".into())
        })
    }
}

// ============================================================================
// Windows Implementation
// ============================================================================
#[cfg(target_os = "windows")]
mod windows {
    use super::*;
    use clipboard_win::{formats, get_clipboard, set_clipboard, Clipboard, Getter, Setter};
    use std::mem;

    const DROPEFFECT_COPY: u32 = 1;
    const DROPEFFECT_MOVE: u32 = 2;

    /// Copy file paths to the system clipboard (Windows)
    pub fn copy_to_clipboard(paths: &[String], is_cut: bool) -> Result<(), String> {
        if paths.is_empty() {
            return Err("No paths provided".into());
        }

        let _clip =
            Clipboard::new_attempts(10).map_err(|e| format!("Failed to open clipboard: {}", e))?;

        // Build DROPFILES structure
        // Format: DROPFILES header followed by double-null-terminated wide string list
        let wide_paths: Vec<Vec<u16>> = paths
            .iter()
            .map(|p| {
                let mut w: Vec<u16> = p.encode_utf16().collect();
                w.push(0); // null terminator
                w
            })
            .collect();

        let total_chars: usize = wide_paths.iter().map(|w| w.len()).sum::<usize>() + 1; // extra null
        let header_size = mem::size_of::<DROPFILES>();
        let data_size = header_size + total_chars * 2;

        let mut buffer = vec![0u8; data_size];

        // DROPFILES structure
        #[repr(C)]
        #[allow(non_snake_case)]
        struct DROPFILES {
            pFiles: u32,
            pt_x: i32,
            pt_y: i32,
            fNC: i32,
            fWide: i32,
        }

        let header = DROPFILES {
            pFiles: header_size as u32,
            pt_x: 0,
            pt_y: 0,
            fNC: 0,
            fWide: 1, // Unicode
        };

        // Copy header
        unsafe {
            std::ptr::copy_nonoverlapping(
                &header as *const DROPFILES as *const u8,
                buffer.as_mut_ptr(),
                header_size,
            );
        }

        // Copy paths
        let mut offset = header_size;
        for wide in &wide_paths {
            let bytes =
                unsafe { std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2) };
            buffer[offset..offset + bytes.len()].copy_from_slice(bytes);
            offset += bytes.len();
        }
        // Final double-null already zeroed

        // Set CF_HDROP
        formats::CF_HDROP
            .write_clipboard(&buffer)
            .map_err(|e| format!("Failed to write CF_HDROP: {}", e))?;

        // Set Preferred DropEffect
        let effect: u32 = if is_cut {
            DROPEFFECT_MOVE
        } else {
            DROPEFFECT_COPY
        };
        let effect_bytes = effect.to_le_bytes();

        // Register and set "Preferred DropEffect" format
        let format_name = "Preferred DropEffect\0";
        let format_id = unsafe {
            windows::Win32::System::DataExchange::RegisterClipboardFormatA(
                windows::core::PCSTR::from_raw(format_name.as_ptr()),
            )
        };

        if format_id != 0 {
            // Use raw clipboard API to set the custom format
            use windows::Win32::System::DataExchange::*;
            use windows::Win32::System::Memory::*;

            unsafe {
                let hmem = GlobalAlloc(GMEM_MOVEABLE, 4).ok();
                if let Some(hmem) = hmem {
                    let ptr = GlobalLock(hmem);
                    if !ptr.is_null() {
                        std::ptr::copy_nonoverlapping(effect_bytes.as_ptr(), ptr as *mut u8, 4);
                        GlobalUnlock(hmem);
                        if SetClipboardData(
                            format_id,
                            windows::Win32::Foundation::HANDLE(hmem.0 as _),
                        )
                        .is_err()
                        {
                            // `SetClipboardData` takes ownership on success; on failure we must free.
                            let _ = GlobalFree(hmem);
                        }
                    } else {
                        let _ = GlobalFree(hmem);
                    }
                }
            }
        }

        Ok(())
    }

    /// Get clipboard contents information (Windows)
    pub fn get_clipboard_contents() -> Result<ClipboardInfo, String> {
        let _clip =
            Clipboard::new_attempts(10).map_err(|e| format!("Failed to open clipboard: {}", e))?;

        let mut file_paths = Vec::new();
        let mut has_files = false;
        let mut is_cut = false;

        // Try to get CF_HDROP
        if let Ok(data) = formats::CF_HDROP.read_clipboard::<Vec<u8>>() {
            if data.len() > mem::size_of::<DROPFILES>() {
                has_files = true;

                #[repr(C)]
                #[allow(non_snake_case)]
                struct DROPFILES {
                    pFiles: u32,
                    pt_x: i32,
                    pt_y: i32,
                    fNC: i32,
                    fWide: i32,
                }

                let header: DROPFILES =
                    unsafe { std::ptr::read_unaligned(data.as_ptr() as *const DROPFILES) };
                let is_unicode = header.fWide != 0;
                let start = header.pFiles as usize;

                if is_unicode {
                    // Parse Unicode paths
                    let wide_data = &data[start..];
                    let wide_slice = unsafe {
                        std::slice::from_raw_parts(
                            wide_data.as_ptr() as *const u16,
                            wide_data.len() / 2,
                        )
                    };

                    let mut current_start = 0;
                    for (i, &c) in wide_slice.iter().enumerate() {
                        if c == 0 {
                            if i > current_start {
                                let path = String::from_utf16_lossy(&wide_slice[current_start..i]);
                                if !path.is_empty() {
                                    file_paths.push(path);
                                }
                            } else {
                                // Double null = end
                                break;
                            }
                            current_start = i + 1;
                        }
                    }
                }
            }
        }

        // Check Preferred DropEffect
        let format_name = "Preferred DropEffect\0";
        let format_id = unsafe {
            windows::Win32::System::DataExchange::RegisterClipboardFormatA(
                windows::core::PCSTR::from_raw(format_name.as_ptr()),
            )
        };

        if format_id != 0 {
            use windows::Win32::System::DataExchange::*;
            use windows::Win32::System::Memory::*;

            unsafe {
                let handle = GetClipboardData(format_id);
                if let Ok(h) = handle {
                    let ptr = GlobalLock(windows::Win32::Foundation::HGLOBAL(h.0 as _));
                    if !ptr.is_null() {
                        let effect = *(ptr as *const u32);
                        is_cut = effect == DROPEFFECT_MOVE;
                        GlobalUnlock(windows::Win32::Foundation::HGLOBAL(h.0 as _));
                    }
                }
            }
        }

        // Check for image (CF_DIB which we use for extraction)
        let has_image = formats::CF_DIB.is_available();

        Ok(ClipboardInfo {
            has_files,
            has_image,
            file_paths,
            is_cut,
        })
    }

    /// Clear the clipboard (Windows)
    pub fn clear_clipboard() -> Result<(), String> {
        let _clip =
            Clipboard::new_attempts(10).map_err(|e| format!("Failed to open clipboard: {}", e))?;
        clipboard_win::empty().map_err(|e| format!("Failed to clear clipboard: {}", e))
    }

    /// Get image data from clipboard as PNG bytes (Windows)
    pub fn get_clipboard_image() -> Result<Vec<u8>, String> {
        let _clip =
            Clipboard::new_attempts(10).map_err(|e| format!("Failed to open clipboard: {}", e))?;

        // Get DIB data
        if let Ok(dib_data) = formats::CF_DIB.read_clipboard::<Vec<u8>>() {
            // Convert DIB to PNG using the image crate
            // DIB format: BITMAPINFOHEADER followed by pixel data
            if dib_data.len() > 40 {
                // Try to decode as BMP (add BMP file header)
                let mut bmp_data = vec![0u8; 14 + dib_data.len()];
                bmp_data[0] = b'B';
                bmp_data[1] = b'M';
                let file_size = (14 + dib_data.len()) as u32;
                bmp_data[2..6].copy_from_slice(&file_size.to_le_bytes());
                // Reserved
                bmp_data[6..10].copy_from_slice(&[0, 0, 0, 0]);
                // Pixel data offset (after headers)
                let header_size =
                    u32::from_le_bytes([dib_data[0], dib_data[1], dib_data[2], dib_data[3]]);
                let pixel_offset = 14 + header_size;
                bmp_data[10..14].copy_from_slice(&pixel_offset.to_le_bytes());
                bmp_data[14..].copy_from_slice(&dib_data);

                // Use image crate to convert
                if let Ok(img) = image::load_from_memory(&bmp_data) {
                    let mut png_data = Vec::new();
                    if img
                        .write_to(
                            &mut std::io::Cursor::new(&mut png_data),
                            image::ImageFormat::Png,
                        )
                        .is_ok()
                    {
                        return Ok(png_data);
                    }
                }
            }
        }

        Err("No image data in clipboard".into())
    }
}

// ============================================================================
// Linux Implementation
// ============================================================================
#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::process::Command;

    /// Copy file paths to the system clipboard (Linux)
    /// Uses xclip to set multiple clipboard formats for maximum compatibility
    pub fn copy_to_clipboard(paths: &[String], is_cut: bool) -> Result<(), String> {
        if paths.is_empty() {
            return Err("No paths provided".into());
        }

        // Format for x-special/gnome-copied-files
        // Format: "copy\nfile:///path1\nfile:///path2" or "cut\nfile:///path1\n..."
        let prefix = if is_cut { "cut" } else { "copy" };
        let uri_list: String = paths
            .iter()
            .map(|p| {
                let encoded = urlencoding::encode(p);
                format!("file://{}", encoded.replace("%2F", "/"))
            })
            .collect::<Vec<_>>()
            .join("\n");

        let gnome_format = format!("{}\n{}", prefix, uri_list);

        // Try xclip first (most common). xclip and xsel keep running after the app exits to
        // serve the clipboard, so they must not hold the app's stdout and stderr open: a caller
        // reading those (a test harness, `marlin | tee`) would wait for them forever.
        let xclip_result = Command::new("xclip")
            .args([
                "-selection",
                "clipboard",
                "-t",
                "x-special/gnome-copied-files",
            ])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();

        if let Ok(mut child) = xclip_result {
            if let Some(stdin) = child.stdin.as_mut() {
                use std::io::Write;
                let _ = stdin.write_all(gnome_format.as_bytes());
            }
            let _ = child.wait();

            // Also set text/uri-list for broader compatibility
            if let Ok(mut child2) = Command::new("xclip")
                .args(["-selection", "clipboard", "-t", "text/uri-list"])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
            {
                if let Some(stdin) = child2.stdin.as_mut() {
                    use std::io::Write;
                    let _ = stdin.write_all(uri_list.as_bytes());
                }
                let _ = child2.wait();
            }

            return Ok(());
        }

        // Fallback to xsel
        let xsel_result = Command::new("xsel")
            .args(["--clipboard", "--input"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();

        if let Ok(mut child) = xsel_result {
            if let Some(stdin) = child.stdin.as_mut() {
                use std::io::Write;
                // xsel doesn't support MIME types directly, use plain paths
                let plain = paths.join("\n");
                let _ = stdin.write_all(plain.as_bytes());
            }
            let _ = child.wait();
            return Ok(());
        }

        Err("No clipboard tool available (install xclip or xsel)".into())
    }

    /// Get clipboard contents information (Linux)
    pub fn get_clipboard_contents() -> Result<ClipboardInfo, String> {
        let mut file_paths = Vec::new();
        let mut is_cut = false;
        let mut has_files = false;

        // Try x-special/gnome-copied-files first
        let gnome_result = Command::new("xclip")
            .args([
                "-selection",
                "clipboard",
                "-t",
                "x-special/gnome-copied-files",
                "-o",
            ])
            .output();

        if let Ok(output) = gnome_result {
            if output.status.success() {
                let content = String::from_utf8_lossy(&output.stdout);
                let lines: Vec<&str> = content.lines().collect();
                // The first line is "copy" or "cut". When the clipboard's owner serves only
                // `text/uri-list`, xclip answers with that list instead, and its first line is a file.
                let action = lines.first().map(|line| line.trim().to_ascii_lowercase());

                if matches!(action.as_deref(), Some("copy" | "cut")) {
                    is_cut = action.as_deref() == Some("cut");

                    // Remaining lines are file URIs
                    for line in lines.iter().skip(1) {
                        let trimmed = line.trim();
                        if let Some(path) = trimmed.strip_prefix("file://") {
                            // URL decode the path
                            if let Ok(decoded) = urlencoding::decode(path) {
                                file_paths.push(decoded.into_owned());
                                has_files = true;
                            }
                        }
                    }
                }
            }
        }

        // Fallback to text/uri-list if no gnome format
        if !has_files {
            let uri_result = Command::new("xclip")
                .args(["-selection", "clipboard", "-t", "text/uri-list", "-o"])
                .output();

            if let Ok(output) = uri_result {
                if output.status.success() {
                    let content = String::from_utf8_lossy(&output.stdout);
                    for line in content.lines() {
                        let trimmed = line.trim();
                        if let Some(path) = trimmed.strip_prefix("file://") {
                            if let Ok(decoded) = urlencoding::decode(path) {
                                file_paths.push(decoded.into_owned());
                                has_files = true;
                            }
                        }
                    }
                }
            }
        }

        // Fallback to xsel for plain text paths if xclip didn't work
        if !has_files {
            let xsel_result = Command::new("xsel")
                .args(["--clipboard", "--output"])
                .output();

            if let Ok(output) = xsel_result {
                if output.status.success() {
                    let content = String::from_utf8_lossy(&output.stdout);
                    for line in content.lines() {
                        let trimmed = line.trim();
                        // Check if it's a file:// URI
                        if let Some(path) = trimmed.strip_prefix("file://") {
                            if let Ok(decoded) = urlencoding::decode(path) {
                                file_paths.push(decoded.into_owned());
                                has_files = true;
                            }
                        } else if trimmed.starts_with('/') {
                            // Plain absolute path
                            file_paths.push(trimmed.to_string());
                            has_files = true;
                        }
                    }
                }
            }
        }

        // Check for image
        let image_result = Command::new("xclip")
            .args(["-selection", "clipboard", "-t", "TARGETS", "-o"])
            .output();

        let has_image = if let Ok(output) = image_result {
            let targets = String::from_utf8_lossy(&output.stdout);
            targets.contains("image/png") || targets.contains("image/jpeg")
        } else {
            false
        };

        Ok(ClipboardInfo {
            has_files,
            has_image,
            file_paths,
            is_cut,
        })
    }

    /// Clear the clipboard (Linux). xclip serves an empty selection with no file targets, so
    /// `get_clipboard_contents` finds no files.
    pub fn clear_clipboard() -> Result<(), String> {
        let quiet = |command: &mut Command| {
            command
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|status| status.success())
        };
        if quiet(Command::new("xclip").args(["-selection", "clipboard", "-i", "/dev/null"])) {
            return Ok(());
        }
        if quiet(Command::new("xsel").args(["--clipboard", "--clear"])) {
            return Ok(());
        }
        Err("No clipboard tool available (install xclip or xsel)".into())
    }

    /// Get image data from clipboard as PNG bytes (Linux)
    pub fn get_clipboard_image() -> Result<Vec<u8>, String> {
        // Try PNG first
        let png_result = Command::new("xclip")
            .args(["-selection", "clipboard", "-t", "image/png", "-o"])
            .output();

        if let Ok(output) = png_result {
            if output.status.success() && !output.stdout.is_empty() {
                return Ok(output.stdout);
            }
        }

        // Try JPEG and convert
        let jpeg_result = Command::new("xclip")
            .args(["-selection", "clipboard", "-t", "image/jpeg", "-o"])
            .output();

        if let Ok(output) = jpeg_result {
            if output.status.success() && !output.stdout.is_empty() {
                // Convert JPEG to PNG using image crate
                if let Ok(img) = image::load_from_memory(&output.stdout) {
                    let mut png_data = Vec::new();
                    if img
                        .write_to(
                            &mut std::io::Cursor::new(&mut png_data),
                            image::ImageFormat::Png,
                        )
                        .is_ok()
                    {
                        return Ok(png_data);
                    }
                }
            }
        }

        Err("No image data in clipboard".into())
    }
}

// ============================================================================
// Public API (platform dispatch)
// ============================================================================

/// Copy file paths to the system clipboard
#[cfg(target_os = "macos")]
pub fn copy_to_clipboard(paths: &[String], is_cut: bool) -> Result<(), String> {
    macos::copy_to_clipboard(paths, is_cut)
}

#[cfg(target_os = "windows")]
pub fn copy_to_clipboard(paths: &[String], is_cut: bool) -> Result<(), String> {
    windows::copy_to_clipboard(paths, is_cut)
}

#[cfg(target_os = "linux")]
pub fn copy_to_clipboard(paths: &[String], is_cut: bool) -> Result<(), String> {
    linux::copy_to_clipboard(paths, is_cut)
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
pub fn copy_to_clipboard(_paths: &[String], _is_cut: bool) -> Result<(), String> {
    Err("Clipboard not supported on this platform".into())
}

/// Get clipboard contents information
#[cfg(target_os = "macos")]
pub fn get_clipboard_contents() -> Result<ClipboardInfo, String> {
    macos::get_clipboard_contents()
}

#[cfg(target_os = "windows")]
pub fn get_clipboard_contents() -> Result<ClipboardInfo, String> {
    windows::get_clipboard_contents()
}

#[cfg(target_os = "linux")]
pub fn get_clipboard_contents() -> Result<ClipboardInfo, String> {
    linux::get_clipboard_contents()
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
pub fn get_clipboard_contents() -> Result<ClipboardInfo, String> {
    Ok(ClipboardInfo {
        has_files: false,
        has_image: false,
        file_paths: Vec::new(),
        is_cut: false,
    })
}

/// Clear the system clipboard
#[cfg(target_os = "macos")]
pub fn clear_clipboard() -> Result<(), String> {
    macos::clear_clipboard()
}

#[cfg(target_os = "windows")]
pub fn clear_clipboard() -> Result<(), String> {
    windows::clear_clipboard()
}

#[cfg(target_os = "linux")]
pub fn clear_clipboard() -> Result<(), String> {
    linux::clear_clipboard()
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
pub fn clear_clipboard() -> Result<(), String> {
    Err("Clipboard not supported on this platform".into())
}

/// Writes the entries' paths to the OS clipboard, then keeps the entries when this is a cut. A copy
/// leaves no record.
pub fn put_files_on_clipboard(entries: Vec<Written>, is_cut: bool) -> Result<(), String> {
    let mut cut = CUT.lock().unwrap_or_else(PoisonError::into_inner);
    let paths: Vec<String> = entries.iter().map(|entry| entry.path.clone()).collect();
    copy_to_clipboard(&paths, is_cut)?;
    *cut = is_cut.then_some(entries);
    Ok(())
}

/// The clipboard as Marlin reports it. Marlin's cut names its items while the clipboard still holds
/// that cut, and each remote item's stamp. A cut of temp copies whose items Marlin does not know,
/// as after a restart, reads as a copy: Marlin cannot delete originals it does not know, so moving
/// their stand-ins would only look like a move.
fn contents(cut: Option<&[Written]>, mut info: ClipboardInfo) -> ClipboardContents {
    let own = cut.filter(|entries| {
        info.is_cut && entries.iter().map(|entry| &entry.path).eq(&info.file_paths)
    });
    if own.is_none()
        && info.is_cut
        && info
            .file_paths
            .iter()
            .any(|path| crate::locations::is_temp_copy(Path::new(path)))
    {
        info.is_cut = false;
    }
    let cut_items = own
        .map(|entries| entries.iter().map(|entry| entry.item.clone()).collect())
        .unwrap_or_default();
    ClipboardContents { info, cut_items }
}

/// Get image data from clipboard as PNG bytes
#[cfg(target_os = "macos")]
pub fn get_clipboard_image() -> Result<Vec<u8>, String> {
    macos::get_clipboard_image()
}

#[cfg(target_os = "windows")]
pub fn get_clipboard_image() -> Result<Vec<u8>, String> {
    windows::get_clipboard_image()
}

#[cfg(target_os = "linux")]
pub fn get_clipboard_image() -> Result<Vec<u8>, String> {
    linux::get_clipboard_image()
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
pub fn get_clipboard_image() -> Result<Vec<u8>, String> {
    Err("Clipboard not supported on this platform".into())
}

// ============================================================================
// Image Paste
// ============================================================================

/// Paste an image from clipboard to a file
pub fn paste_image(destination: &str, filename: Option<&str>) -> Result<PasteImageResult, String> {
    let image_data = get_clipboard_image()?;

    let dest_path = Path::new(destination);
    if !dest_path.exists() {
        return Err(format!("Destination does not exist: {}", destination));
    }
    if !dest_path.is_dir() {
        return Err(format!("Destination is not a directory: {}", destination));
    }

    // Generate filename with timestamp
    let file_name = if let Some(name) = filename {
        name.to_string()
    } else {
        let now = chrono::Local::now();
        // Use dashes instead of colons for Windows compatibility
        format!("Screenshot {}.png", now.format("%Y-%m-%d at %H-%M-%S"))
    };

    let final_target = allocate_unique_path(dest_path, &file_name, None)
        .map_err(|e| format!("Failed to allocate unique path: {}", e))?;

    std::fs::write(&final_target, &image_data)
        .map_err(|e| format!("Failed to write image: {}", e))?;

    Ok(PasteImageResult {
        path: final_target.to_string_lossy().into_owned(),
    })
}

// ============================================================================
// Tauri Commands
// ============================================================================

/// Copy file paths to the system clipboard
#[tauri::command]
pub async fn clipboard_copy_files(paths: Vec<String>, is_cut: bool) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        let entries = paths
            .into_iter()
            .map(|p| Written {
                path: p.clone(),
                item: CutItem { path: p, stamp: None },
            })
            .collect();
        put_files_on_clipboard(entries, is_cut)
    })
    .await
    .map_err(|e| format!("Task failed: {}", e))?
}

/// Get clipboard contents information
#[tauri::command]
pub async fn clipboard_get_contents() -> Result<ClipboardContents, String> {
    tokio::task::spawn_blocking(|| {
        // Read under the lock, so a write cannot land between the read and the record it is
        // checked against.
        let cut = CUT.lock().unwrap_or_else(PoisonError::into_inner);
        let info = get_clipboard_contents()?;
        Ok(contents(cut.as_deref(), info))
    })
    .await
    .map_err(|e| format!("Task failed: {}", e))?
}

/// Clear the system clipboard
#[tauri::command]
pub async fn clipboard_clear() -> Result<(), String> {
    tokio::task::spawn_blocking(|| {
        let mut cut = CUT.lock().unwrap_or_else(PoisonError::into_inner);
        clear_clipboard()?;
        *cut = None;
        Ok(())
    })
    .await
    .map_err(|e| format!("Task failed: {}", e))?
}

/// Paste an image from clipboard to destination
#[tauri::command]
pub async fn clipboard_paste_image(
    destination: String,
    filename: Option<String>,
) -> Result<PasteImageResult, String> {
    tokio::task::spawn_blocking(move || paste_image(&destination, filename.as_deref()))
        .await
        .map_err(|e| format!("Task failed: {}", e))?
}

#[cfg(test)]
mod tests {
    use super::{contents, ClipboardContents, ClipboardInfo, CutItem, Stamp, Written};
    use chrono::{DateTime, Utc};

    fn temp_copies(names: &[&str]) -> Vec<String> {
        names
            .iter()
            .map(|name| {
                std::env::temp_dir()
                    .join("marlin-test-clipboard")
                    .join("key")
                    .join(name)
                    .to_string_lossy()
                    .into_owned()
            })
            .collect()
    }

    fn info(file_paths: &[&str], is_cut: bool) -> ClipboardInfo {
        ClipboardInfo {
            has_files: !file_paths.is_empty(),
            has_image: false,
            file_paths: file_paths.iter().map(|path| (*path).to_string()).collect(),
            is_cut,
        }
    }

    fn item(path: &str) -> CutItem {
        CutItem {
            path: path.to_string(),
            stamp: None,
        }
    }

    fn entry(path: &str, item_path: &str) -> Written {
        Written {
            path: path.to_string(),
            item: item(item_path),
        }
    }

    fn remote_cut() -> Vec<Written> {
        vec![entry(
            "/tmp/marlin-sftp-downloads/1/a.txt",
            "sftp://host/dir/a.txt",
        )]
    }

    fn stamped(path: &str, item_path: &str, stamp: Stamp) -> Written {
        Written {
            path: path.to_string(),
            item: CutItem {
                path: item_path.to_string(),
                stamp: Some(stamp),
            },
        }
    }

    #[test]
    fn a_cut_whose_paths_the_clipboard_holds_returns_its_items() {
        let cut = remote_cut();
        let info = info(&["/tmp/marlin-sftp-downloads/1/a.txt"], true);

        assert_eq!(
            contents(Some(&cut), info).cut_items,
            vec![item("sftp://host/dir/a.txt")]
        );
    }

    #[test]
    fn a_cut_whose_paths_the_clipboard_holds_as_a_copy_returns_no_items() {
        let cut = remote_cut();
        let info = info(&["/tmp/marlin-sftp-downloads/1/a.txt"], false);

        assert!(contents(Some(&cut), info).cut_items.is_empty());
    }

    #[test]
    fn other_paths_on_the_clipboard_return_nothing() {
        let cut = remote_cut();
        let info = info(&["/home/me/b.txt"], true);

        assert!(contents(Some(&cut), info).cut_items.is_empty());
    }

    #[test]
    fn the_same_paths_in_another_order_return_nothing() {
        let cut = vec![entry("/tmp/a.txt", "/tmp/a.txt"), entry("/tmp/b.txt", "/tmp/b.txt")];
        let info = info(&["/tmp/b.txt", "/tmp/a.txt"], true);

        assert!(contents(Some(&cut), info).cut_items.is_empty());
    }

    #[test]
    fn no_record_returns_nothing() {
        let info = info(&["/tmp/marlin-sftp-downloads/1/a.txt"], true);

        assert!(contents(None, info).cut_items.is_empty());
    }

    #[test]
    fn a_cut_of_temp_copies_with_no_record_reads_as_a_copy() {
        let paths = temp_copies(&["a.txt", "b.txt"]);
        let got = contents(None, info(&[paths[0].as_str(), paths[1].as_str()], true));

        assert!(!got.info.is_cut);
        assert!(got.cut_items.is_empty());
        assert_eq!(got.info.file_paths, paths);
    }

    #[test]
    fn a_cut_of_temp_copies_whose_record_matches_stays_a_cut() {
        let paths = temp_copies(&["a.txt"]);
        let cut = vec![entry(&paths[0], "sftp://host/dir/a.txt")];
        let got = contents(Some(&cut), info(&[paths[0].as_str()], true));

        assert!(got.info.is_cut);
        assert_eq!(got.cut_items, vec![item("sftp://host/dir/a.txt")]);
    }

    #[test]
    fn a_cut_of_temp_copies_with_a_record_of_other_paths_reads_as_a_copy() {
        let paths = temp_copies(&["a.txt"]);
        let cut = vec![entry("/home/me/other.txt", "sftp://host/other.txt")];
        let got = contents(Some(&cut), info(&[paths[0].as_str()], true));

        assert!(!got.info.is_cut);
        assert!(got.cut_items.is_empty());
    }

    #[test]
    fn a_cut_of_local_files_with_no_record_stays_a_cut() {
        let got = contents(None, info(&["/home/me/a.txt"], true));

        assert!(got.info.is_cut);
        assert!(got.cut_items.is_empty());
    }

    #[test]
    fn a_copy_stays_a_copy() {
        let paths = temp_copies(&["a.txt"]);
        let got = contents(None, info(&[paths[0].as_str()], false));

        assert!(!got.info.is_cut);
        assert!(got.cut_items.is_empty());
    }

    #[test]
    fn clipboard_contents_serializes_flat() {
        let contents = ClipboardContents {
            info: info(&["/home/me/a.txt"], true),
            cut_items: vec![item("/home/me/a.txt")],
        };

        let value = serde_json::to_value(&contents).unwrap();
        assert!(value["cutItems"][0].get("stamp").is_none());
        assert_eq!(
            value,
            serde_json::json!({
                "hasFiles": true,
                "hasImage": false,
                "filePaths": ["/home/me/a.txt"],
                "isCut": true,
                "cutItems": [{ "path": "/home/me/a.txt" }]
            })
        );
    }

    #[test]
    fn a_matching_remote_cut_reports_its_stamp() {
        let modified = DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let cut = vec![stamped(
            "/tmp/marlin-sftp-downloads/1/a.txt",
            "sftp://host/dir/a.txt",
            Stamp { size: 7, modified, racy: false },
        )];
        let got = contents(
            Some(&cut),
            info(&["/tmp/marlin-sftp-downloads/1/a.txt"], true),
        );

        assert_eq!(
            got.cut_items,
            vec![CutItem {
                path: "sftp://host/dir/a.txt".to_string(),
                stamp: Some(Stamp { size: 7, modified, racy: false }),
            }]
        );
    }

    #[test]
    fn a_cut_that_does_not_match_reports_no_stamps() {
        let modified = DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let cut = vec![stamped(
            "/tmp/marlin-sftp-downloads/1/a.txt",
            "sftp://host/dir/a.txt",
            Stamp { size: 7, modified, racy: false },
        )];
        let got = contents(Some(&cut), info(&["/home/me/b.txt"], true));

        assert!(got.cut_items.is_empty());
    }

    #[test]
    fn a_remote_item_serializes_its_stamp() {
        let modified = DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let contents = ClipboardContents {
            info: info(&["/tmp/marlin-sftp-downloads/1/a.txt"], true),
            cut_items: vec![CutItem {
                path: "sftp://host/dir/a.txt".to_string(),
                stamp: Some(Stamp { size: 7, modified, racy: false }),
            }],
        };
        let time = serde_json::to_value(modified).unwrap();

        assert_eq!(
            serde_json::to_value(&contents).unwrap(),
            serde_json::json!({
                "hasFiles": true,
                "hasImage": false,
                "filePaths": ["/tmp/marlin-sftp-downloads/1/a.txt"],
                "isCut": true,
                "cutItems": [{
                    "path": "sftp://host/dir/a.txt",
                    "stamp": { "size": 7, "modified": time }
                }]
            })
        );
    }

    fn at(rfc3339: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(rfc3339)
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn a_modified_time_one_second_before_the_downloads_second_is_not_racy() {
        let started = at("2026-01-01T00:00:00.500Z");
        let modified = at("2025-12-31T23:59:59Z");

        assert!(!Stamp::new(7, modified, started).racy);
    }

    #[test]
    fn a_modified_time_in_the_downloads_second_is_racy() {
        let started = at("2026-01-01T00:00:00.500Z");
        let later = at("2026-01-01T00:00:00.750Z");
        let earlier = at("2026-01-01T00:00:00.100Z");

        assert!(Stamp::new(7, later, started).racy);
        assert!(Stamp::new(7, earlier, started).racy);
    }

    #[test]
    fn a_modified_time_after_the_downloads_second_is_racy() {
        let started = at("2026-01-01T00:00:00.500Z");
        let modified = at("2026-01-01T00:00:01Z");

        assert!(Stamp::new(7, modified, started).racy);
    }

    #[test]
    fn matches_accepts_the_same_size_and_time_only_when_the_stamp_is_not_racy() {
        let started = at("2026-01-01T00:00:00.500Z");
        let modified = at("2025-12-31T23:59:59Z");
        let stamp = Stamp::new(7, modified, started);
        let racy = Stamp::new(7, at("2026-01-01T00:00:00.750Z"), started);

        assert!(stamp.matches(7, modified));
        assert!(!stamp.matches(8, modified));
        assert!(!stamp.matches(7, at("2026-01-01T00:00:00Z")));
        assert!(!racy.matches(7, at("2026-01-01T00:00:00.750Z")));
    }

    #[test]
    fn a_stamp_writes_racy_only_when_it_is_racy() {
        let started = at("2026-01-01T00:00:00.500Z");
        let calm = Stamp::new(7, at("2025-12-31T23:59:59Z"), started);
        let racy = Stamp::new(7, started, started);

        assert!(serde_json::to_value(calm).unwrap().get("racy").is_none());
        assert_eq!(serde_json::to_value(racy).unwrap()["racy"].as_bool(), Some(true));
    }
}
