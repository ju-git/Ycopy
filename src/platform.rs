//! Thin Win32 helpers (the only `unsafe` code outside the GUI toolkit).

use windows_sys::Win32::Foundation::{GENERIC_WRITE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Globalization::GetUserDefaultLocaleName;
use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_SHARE_WRITE, OPEN_EXISTING};
use windows_sys::Win32::System::Console::{
    ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE,
    SetStdHandle,
};

/// Size of the client area of a window, in pixels.
pub fn client_size(hwnd: *mut std::ffi::c_void) -> Option<(i32, i32)> {
    let mut rect = windows_sys::Win32::Foundation::RECT { left: 0, top: 0, right: 0, bottom: 0 };
    // SAFETY: `rect` is a valid out-pointer; an invalid HWND just makes the call fail.
    let ok = unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut rect) };
    (ok != 0).then_some((rect.right - rect.left, rect.bottom - rect.top))
}

/// Raises a child window above its siblings and stops siblings (e.g. the status
/// bar it overlaps) from painting over it.
pub fn raise_child(hwnd: *mut std::ffi::c_void) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GWL_STYLE, GetWindowLongPtrW, HWND_TOP, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowLongPtrW,
        SetWindowPos, WS_CLIPSIBLINGS,
    };
    // SAFETY: plain Win32 calls; an invalid HWND just makes them fail.
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        SetWindowLongPtrW(hwnd, GWL_STYLE, style | WS_CLIPSIBLINGS as isize);
        SetWindowPos(hwnd, HWND_TOP, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
    }
}

/// Where the mouse cursor is over a report-style list view: `Some((row, column))`
/// on a row, `None` on the empty area. (Hit-tests the cursor position itself,
/// because the control's own click notification is not reliable on blank space.)
pub fn list_view_hit_test(hwnd: *mut std::ffi::c_void) -> Option<(usize, usize)> {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetCursorPos, SendMessageW};

    const LVM_SUBITEMHITTEST: u32 = 0x1000 + 57;
    #[repr(C)]
    struct HitTestInfo {
        pt: POINT,
        flags: u32,
        item: i32,
        sub_item: i32,
        group: i32,
    }

    let mut pt = POINT { x: 0, y: 0 };
    // SAFETY: `pt` and `info` are valid for the duration of the calls; an invalid HWND just makes them fail.
    unsafe {
        if GetCursorPos(&mut pt) == 0 || ScreenToClient(hwnd, &mut pt) == 0 {
            return None;
        }
        let mut info = HitTestInfo { pt, flags: 0, item: -1, sub_item: 0, group: 0 };
        SendMessageW(hwnd, LVM_SUBITEMHITTEST, 0, &mut info as *mut HitTestInfo as isize);
        (info.item >= 0 && info.sub_item >= 0).then_some((info.item as usize, info.sub_item as usize))
    }
}

/// Asks a status bar to re-fit itself to its parent (after the parent was resized).
pub fn refit_status_bar(hwnd: *mut std::ffi::c_void) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_SIZE};
    // SAFETY: plain Win32 call; an invalid HWND just makes it fail.
    unsafe {
        SendMessageW(hwnd, WM_SIZE, 0, 0);
    }
}

/// Marks the whole client area of a window as needing a repaint.
pub fn invalidate(hwnd: *mut std::ffi::c_void) {
    // SAFETY: plain Win32 call; an invalid HWND just makes it fail.
    unsafe {
        windows_sys::Win32::Graphics::Gdi::InvalidateRect(hwnd, std::ptr::null(), 0);
    }
}

/// Paints the throughput graph (filled area + line over a light grid, like the
/// Windows copy dialog) into a canvas, in response to its paint event.
/// `samples` are rates in bytes per second, `max` is the top of the vertical axis.
pub fn paint_rate_graph(hwnd: *mut std::ffi::c_void, samples: &[f64], max: f64, label: &str) {
    use windows_sys::Win32::Foundation::{POINT, RECT};
    use windows_sys::Win32::Graphics::Gdi::{
        BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreatePen, CreateSolidBrush,
        DEFAULT_GUI_FONT, DeleteDC, DeleteObject, EndPaint, FillRect, FrameRect, GetStockObject, LineTo,
        MoveToEx, NULL_PEN, PAINTSTRUCT, PS_SOLID, Polygon, Polyline, SRCCOPY, SelectObject, SetBkMode,
        SetTextColor, TRANSPARENT, TextOutW,
    };

    const fn rgb(r: u32, g: u32, b: u32) -> u32 {
        r | (g << 8) | (b << 16)
    }
    const BACKGROUND: u32 = rgb(255, 255, 255);
    const GRID: u32 = rgb(232, 232, 232);
    const BORDER: u32 = rgb(190, 190, 190);
    const LINE: u32 = rgb(0, 120, 212);
    const FILL: u32 = rgb(204, 228, 247);
    const TEXT: u32 = rgb(60, 60, 60);

    let Some((w, h)) = client_size(hwnd) else { return };
    if w < 4 || h < 4 {
        return;
    }

    // SAFETY: every GDI object created below is released before returning, and
    // all pointers passed are valid for the duration of the calls.
    unsafe {
        let mut ps: PAINTSTRUCT = std::mem::zeroed();
        let hdc = BeginPaint(hwnd, &mut ps);
        if hdc.is_null() {
            return;
        }
        // Draw off-screen, then copy in one go: no flicker.
        let mem = CreateCompatibleDC(hdc);
        let bitmap = CreateCompatibleBitmap(hdc, w, h);
        let old_bitmap = SelectObject(mem, bitmap);

        let full = RECT { left: 0, top: 0, right: w, bottom: h };
        let brush = CreateSolidBrush(BACKGROUND);
        FillRect(mem, &full, brush);
        DeleteObject(brush);

        // Grid: 3 horizontal and 5 vertical lines.
        let grid_pen = CreatePen(PS_SOLID, 1, GRID);
        let old_pen = SelectObject(mem, grid_pen);
        for i in 1..4 {
            let y = h * i / 4;
            MoveToEx(mem, 0, y, std::ptr::null_mut());
            LineTo(mem, w, y);
        }
        for i in 1..6 {
            let x = w * i / 6;
            MoveToEx(mem, x, 0, std::ptr::null_mut());
            LineTo(mem, x, h);
        }

        if !samples.is_empty() && max > 0.0 {
            let top = 22; // room for the label
            let plot_h = (h - 2 - top).max(1) as f64;
            let n = samples.len();
            let mut points: Vec<POINT> = samples
                .iter()
                .enumerate()
                .map(|(i, &rate)| {
                    let x = if n == 1 { 0 } else { (i as f64 * (w - 1) as f64 / (n - 1) as f64) as i32 };
                    let y = (h - 2) - (rate / max * plot_h).clamp(0.0, plot_h) as i32;
                    POINT { x, y }
                })
                .collect();
            if n == 1 {
                points.push(POINT { x: w - 1, y: points[0].y });
            }

            // Area under the curve.
            let mut area = points.clone();
            let last_x = area[area.len() - 1].x;
            area.push(POINT { x: last_x, y: h - 1 });
            area.push(POINT { x: area[0].x, y: h - 1 });
            let fill = CreateSolidBrush(FILL);
            let old_brush = SelectObject(mem, fill);
            SelectObject(mem, GetStockObject(NULL_PEN));
            Polygon(mem, area.as_ptr(), area.len() as i32);
            SelectObject(mem, old_brush);
            DeleteObject(fill);

            // The curve itself.
            let line_pen = CreatePen(PS_SOLID, 2, LINE);
            SelectObject(mem, line_pen);
            Polyline(mem, points.as_ptr(), points.len() as i32);
            SelectObject(mem, old_pen);
            DeleteObject(line_pen);
        } else {
            SelectObject(mem, old_pen);
        }
        DeleteObject(grid_pen);

        // Border, then the label in the top-left corner.
        let border = CreateSolidBrush(BORDER);
        FrameRect(mem, &full, border);
        DeleteObject(border);
        let old_font = SelectObject(mem, GetStockObject(DEFAULT_GUI_FONT));
        SetBkMode(mem, TRANSPARENT as i32);
        SetTextColor(mem, TEXT);
        let text: Vec<u16> = label.encode_utf16().collect();
        TextOutW(mem, 8, 4, text.as_ptr(), text.len() as i32);
        SelectObject(mem, old_font);

        BitBlt(hdc, 0, 0, w, h, mem, 0, 0, SRCCOPY);
        SelectObject(mem, old_bitmap);
        DeleteObject(bitmap);
        DeleteDC(mem);
        EndPaint(hwnd, &ps);
    }
}

/// The user's locale name, e.g. `fr-FR`.
pub fn user_locale() -> Option<String> {
    let mut buf = [0u16; 85]; // LOCALE_NAME_MAX_LENGTH
    // SAFETY: the buffer is valid for `buf.len()` UTF-16 units.
    let n = unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), buf.len() as i32) };
    (n > 1).then(|| String::from_utf16_lossy(&buf[..(n - 1) as usize]))
}

/// The executable uses the GUI subsystem, so it starts without a console.
/// In command-line mode, attach to the parent console (if any) and make the
/// standard output/error streams usable, unless they were redirected.
pub fn attach_parent_console() {
    // SAFETY: plain Win32 calls with valid arguments.
    unsafe {
        if AttachConsole(ATTACH_PARENT_PROCESS) == 0 {
            return; // no parent console (e.g. launched from Explorer)
        }
        let conout: Vec<u16> = "CONOUT$\0".encode_utf16().collect();
        for std in [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            let current = GetStdHandle(std);
            if current.is_null() || current == INVALID_HANDLE_VALUE {
                let h = CreateFileW(
                    conout.as_ptr(),
                    GENERIC_WRITE,
                    FILE_SHARE_WRITE,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    0,
                    std::ptr::null_mut(),
                );
                if h != INVALID_HANDLE_VALUE {
                    SetStdHandle(std, h);
                }
            }
        }
    }
}
