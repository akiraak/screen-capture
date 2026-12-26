//! 設定画面: キー（画像を撮る、動画を撮る、画面全体を録画する）、保存先、ログオン時の起動、右クリックのメニュー。
//! 保存するまでは何も変わらない。
//! 見た目は編集画面と同じ黒（theme.rs）。1 つだけ開く。

use std::cell::{Cell, RefCell};
use std::path::PathBuf;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::draw::{Icon, G};
use crate::hotkey::{self, HotKey, MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN};
use crate::settings::{Settings, KEYS, KEY_LABELS};
use crate::theme::*;
use crate::{app, autostart, context_menu, win};

const CLASS: PCWSTR = w!("ScreenCaptureSettings");

// 大きさ（96 dpi のとき）
const W: i32 = 520;
const PAD: i32 = 28;
const FIELD_H: i32 = 44;
const BTN_H: i32 = 36;

const C_FIELD: u32 = 0x1a1a1a;
const C_FIELD_LINE: u32 = 0x2e2e2e;
const C_ERROR: u32 = 0xff7a72;

thread_local! {
    static WINDOW: Cell<isize> = const { Cell::new(0) };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Item {
    /// キーの欄。Settings::keys() の何番目か
    Key(usize),
    Change,
    Open,
    /// SWITCHES の何番目か
    Switch(usize),
    Cancel,
    Save,
}

const SWITCHES: [&str; 2] = ["ログオン時に起動する", "PNG と MP4 の右クリックのメニューに出す"];

struct Ui {
    draft: Settings,
    /// SWITCHES の順に、自動起動と右クリックのメニュー
    on: [bool; 2],
    /// キーを押すのを待っている欄
    recording: Option<usize>,
    /// 待っている間に押している修飾キー
    rec_mods: u32,
    key_error: Option<String>,
    error: Option<String>,
    hover: Option<Item>,
    dpi: u32,
    font: HFONT,
    font_bold: HFONT,
    font_small: HFONT,
    font_key: HFONT,
}

impl Ui {
    fn u(&self, v: i32) -> i32 {
        v * self.dpi as i32 / 96
    }

    fn set_dpi(&mut self, dpi: u32) {
        self.dpi = dpi;
        unsafe {
            for f in [self.font, self.font_bold, self.font_small, self.font_key] {
                if !f.is_invalid() {
                    let _ = DeleteObject(f.into());
                }
            }
        }
        self.font = make_font(self.u(13), FW_NORMAL.0 as i32);
        self.font_bold = make_font(self.u(13), FW_SEMIBOLD.0 as i32);
        self.font_small = make_font(self.u(12), FW_NORMAL.0 as i32);
        self.font_key = make_font(self.u(15), FW_SEMIBOLD.0 as i32);
    }

    // ---- 並び（クライアントの座標） ----

    fn key_label_y(&self, i: usize) -> i32 {
        self.u(24) + i as i32 * (self.u(18) + self.u(6) + self.u(FIELD_H) + self.u(12))
    }

    fn key_field(&self, i: usize) -> RECT {
        let y = self.key_label_y(i) + self.u(18) + self.u(6);
        RECT { left: self.u(PAD), top: y, right: self.u(W - PAD), bottom: y + self.u(FIELD_H) }
    }

    /// キーの欄の下の、説明とエラーの 2 行
    fn key_note(&self) -> RECT {
        let f = self.key_field(KEYS - 1);
        RECT { left: f.left, top: f.bottom + self.u(6), right: f.right, bottom: f.bottom + self.u(6) + 2 * self.u(18) }
    }

    /// key_note の i 行目
    fn note_line(&self, i: i32) -> RECT {
        let n = self.key_note();
        RECT { top: n.top + i * self.u(18), bottom: n.top + (i + 1) * self.u(18), ..n }
    }

    fn dir_label_y(&self) -> i32 {
        self.key_note().bottom + self.u(20)
    }

    fn btn_w(&self, hdc: HDC, label: &str) -> i32 {
        text_w(hdc, self.font, label) + self.u(32)
    }

    /// 保存先の欄と「変更…」「開く」
    fn dir_row(&self, hdc: HDC) -> (RECT, RECT, RECT) {
        let y = self.dir_label_y() + self.u(18) + self.u(8);
        let (b, gap) = (y + self.u(FIELD_H), self.u(8));
        let right = self.u(W - PAD);
        let ow = self.btn_w(hdc, "開く");
        let cw = self.btn_w(hdc, "変更…");
        let open = RECT { left: right - ow, top: y, right, bottom: b };
        let change = RECT { left: open.left - gap - cw, top: y, right: open.left - gap, bottom: b };
        let field = RECT { left: self.u(PAD), top: y, right: change.left - gap, bottom: b };
        (field, change, open)
    }

    fn switch_row(&self, i: usize) -> RECT {
        let first = self.dir_label_y() + self.u(18) + self.u(8) + self.u(FIELD_H) + self.u(24);
        let y = first + i as i32 * self.u(40);
        RECT { left: self.u(PAD), top: y, right: self.u(W - PAD), bottom: y + self.u(32) }
    }

    fn switch(&self, i: usize) -> RECT {
        let r = self.switch_row(i);
        let (w, h) = (self.u(40), self.u(22));
        let t = (r.top + r.bottom - h) / 2;
        RECT { left: r.right - w, top: t, right: r.right, bottom: t + h }
    }

    fn divider_y(&self) -> i32 {
        self.switch_row(SWITCHES.len() - 1).bottom + self.u(24)
    }

    fn footer(&self, hdc: HDC) -> (RECT, RECT) {
        let y = self.divider_y() + 1 + self.u(16);
        let right = self.u(W - PAD);
        let sw = text_w(hdc, self.font_bold, "保存") + self.u(40);
        let cw = self.btn_w(hdc, "キャンセル");
        let save = RECT { left: right - sw, top: y, right, bottom: y + self.u(BTN_H) };
        let cancel = RECT { left: save.left - self.u(8) - cw, top: y, right: save.left - self.u(8), bottom: y + self.u(BTN_H) };
        (cancel, save)
    }

    fn client_h(&self) -> i32 {
        self.divider_y() + 1 + self.u(16) + self.u(BTN_H) + self.u(18)
    }

    fn item_at(&self, hdc: HDC, p: (i32, i32)) -> Option<Item> {
        let (_, change, open) = self.dir_row(hdc);
        let (cancel, save) = self.footer(hdc);
        (0..KEYS)
            .map(|i| (Item::Key(i), self.key_field(i)))
            .chain([(Item::Change, change), (Item::Open, open), (Item::Switch(0), self.switch_row(0)), (Item::Switch(1), self.switch_row(1)), (Item::Cancel, cancel), (Item::Save, save)])
            .find(|(_, r)| contains(r, p))
            .map(|(i, _)| i)
    }
}

fn cell(hwnd: HWND) -> Option<&'static RefCell<Ui>> {
    let p = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<Ui>;
    unsafe { p.as_ref() }
}

fn with<R>(hwnd: HWND, f: impl FnOnce(&mut Ui) -> R) -> Option<R> {
    cell(hwnd)?.try_borrow_mut().ok().map(|mut u| f(&mut u))
}

fn redraw(hwnd: HWND) {
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

/// 押している修飾キー
fn current_mods() -> u32 {
    let down = |vk: VIRTUAL_KEY| unsafe { GetKeyState(vk.0 as i32) } < 0;
    let mut m = 0;
    if down(VK_CONTROL) {
        m |= MOD_CONTROL;
    }
    if down(VK_MENU) {
        m |= MOD_ALT;
    }
    if down(VK_SHIFT) {
        m |= MOD_SHIFT;
    }
    if down(VK_LWIN) || down(VK_RWIN) {
        m |= MOD_WIN;
    }
    m
}

/// i 番目の欄で、キーを押すのを待ちはじめる
fn start_recording(hwnd: HWND, i: usize) {
    if with(hwnd, |u| u.recording.replace(i).is_none()) == Some(true) {
        // 押したキーで撮影や録画が始まらないよう、キーを外しておく
        app::suspend_hotkey();
        unsafe {
            let _ = SetFocus(Some(hwnd));
        }
    }
    with(hwnd, |u| {
        u.rec_mods = 0;
        u.key_error = None;
    });
    redraw(hwnd);
}

fn stop_recording(hwnd: HWND) {
    if with(hwnd, |u| u.recording.take().is_some()) == Some(true) {
        app::resume_hotkey();
    }
    redraw(hwnd);
}

/// 同じキーを 2 つの欄に入れたときの説明
fn duplicate_text(s: &Settings) -> Option<String> {
    s.duplicate().map(|(a, b)| format!("「{}」と「{}」が同じキー。別のキーにする", KEY_LABELS[a], KEY_LABELS[b]))
}

/// キーを押すのを待っている間のキー。受けたら true
fn record_key(hwnd: HWND, vk: u32) -> bool {
    let Some(Some(field)) = with(hwnd, |u| u.recording) else { return false };
    let mods = current_mods();
    if vk == VK_ESCAPE.0 as u32 && mods == 0 {
        stop_recording(hwnd);
        return true;
    }
    if hotkey::is_modifier_vk(vk) {
        with(hwnd, |u| u.rec_mods = mods);
        redraw(hwnd);
        return true;
    }
    match HotKey::new(mods, vk) {
        Ok(k) => {
            // ほかの欄と同じキーは入れない（待ったまま、別のキーを押してもらう）
            let taken = with(hwnd, |u| {
                let mut next = u.draft.clone();
                next.set_key(field, k);
                u.key_error = duplicate_text(&next).map(|_| {
                    let other = (0..KEYS).find(|&i| i != field && next.keys()[i] == k).unwrap_or(0);
                    format!("{} は「{}」で使っている", k, KEY_LABELS[other])
                });
                if u.key_error.is_none() {
                    u.draft = next;
                }
                u.key_error.is_some()
            });
            if taken == Some(false) {
                stop_recording(hwnd);
            } else {
                redraw(hwnd);
            }
        }
        Err(e) => {
            with(hwnd, |u| u.key_error = Some(e.to_string()));
            redraw(hwnd);
        }
    }
    true
}

fn pick_folder(hwnd: HWND) {
    use windows::Win32::System::Com::*;
    let cur = with(hwnd, |u| u.draft.save_dir.clone()).unwrap_or_default();
    let picked = unsafe {
        (|| -> windows::core::Result<PathBuf> {
            let dlg: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
            dlg.SetOptions(dlg.GetOptions()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)?;
            dlg.SetTitle(w!("保存先のフォルダーを選ぶ"))?;
            // いまのフォルダーから始める（無ければ、あるところまでさかのぼる）
            let mut start = Some(cur.as_path());
            while let Some(d) = start {
                if d.is_dir() {
                    let p = win::wide(&d.to_string_lossy());
                    if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(p.as_ptr()), None) {
                        let _ = dlg.SetFolder(&item);
                    }
                    break;
                }
                start = d.parent();
            }
            dlg.Show(Some(hwnd))?;
            let item = dlg.GetResult()?;
            let name = item.GetDisplayName(SIGDN_FILESYSPATH)?;
            let s = name.to_string();
            CoTaskMemFree(Some(name.0 as *const _));
            Ok(PathBuf::from(s.map_err(|_| windows::core::Error::from_thread())?))
        })()
    };
    if let Ok(p) = picked {
        with(hwnd, |u| {
            u.draft.save_dir = p;
            u.error = None;
        });
    }
    redraw(hwnd);
}

fn open_folder(hwnd: HWND) {
    let dir = with(hwnd, |u| u.draft.save_dir.clone()).unwrap_or_default();
    let r = win::open_folder(hwnd, &dir);
    with(hwnd, |u| u.error = r.err());
    redraw(hwnd);
}

/// 保存する。できたら閉じる
fn save(hwnd: HWND) {
    stop_recording(hwnd);
    let Some((draft, [auto, menu])) = with(hwnd, |u| (u.draft.clone(), u.on)) else { return };
    let result = (|| -> Result<(), (bool, String)> {
        // 設定ファイルを手で書いて、同じキーが入っていたとき
        if let Some(e) = duplicate_text(&draft) {
            return Err((true, e));
        }
        std::fs::create_dir_all(&draft.save_dir).map_err(|e| (false, format!("保存先を作れない: {}", e)))?;
        app::apply_settings(draft.clone()).map_err(|e| (true, e))?;
        if auto != autostart::is_enabled() {
            let r = if auto { autostart::enable() } else { autostart::disable() };
            r.map_err(|e| (false, format!("ログオン時の起動を変えられない: {}", e)))?;
        }
        if menu != context_menu::is_enabled() {
            let r = if menu { context_menu::enable() } else { context_menu::disable() };
            r.map_err(|e| (false, format!("右クリックのメニューを変えられない: {}", e)))?;
        }
        Ok(())
    })();
    match result {
        Ok(()) => unsafe {
            let _ = DestroyWindow(hwnd);
        },
        Err((is_key, m)) => {
            with(hwnd, |u| {
                if is_key {
                    u.key_error = Some(m);
                } else {
                    u.error = Some(m);
                }
            });
            redraw(hwnd);
        }
    }
}

fn click(hwnd: HWND, item: Item) {
    match item {
        Item::Key(i) => start_recording(hwnd, i),
        Item::Change => {
            stop_recording(hwnd);
            pick_folder(hwnd);
        }
        Item::Open => open_folder(hwnd),
        Item::Switch(i) => {
            with(hwnd, |u| u.on[i] = !u.on[i]);
            redraw(hwnd);
        }
        Item::Cancel => unsafe {
            let _ = DestroyWindow(hwnd);
        },
        Item::Save => save(hwnd),
    }
}

fn hit(hwnd: HWND, p: (i32, i32)) -> Option<Item> {
    unsafe {
        let hdc = GetDC(Some(hwnd));
        let r = with(hwnd, |u| u.item_at(hdc, p)).flatten();
        ReleaseDC(Some(hwnd), hdc);
        r
    }
}

unsafe extern "system" fn proc_(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_NCDESTROY => {
            let p = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut RefCell<Ui>;
            if !p.is_null() {
                let u = Box::from_raw(p);
                if u.borrow().recording.is_some() {
                    app::resume_hotkey();
                }
                for f in [u.borrow().font, u.borrow().font_bold, u.borrow().font_small, u.borrow().font_key] {
                    let _ = DeleteObject(f.into());
                }
            }
            WINDOW.with(|w| w.set(0));
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_DPICHANGED => {
            let r = &*(lp.0 as *const RECT);
            with(hwnd, |u| u.set_dpi((wp.0 & 0xffff) as u32));
            let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
            redraw(hwnd);
            LRESULT(0)
        }
        WM_ACTIVATE if (wp.0 & 0xffff) as u32 == WA_INACTIVE => {
            stop_recording(hwnd);
            LRESULT(0)
        }
        WM_SETCURSOR if (lp.0 & 0xffff) as u32 == HTCLIENT => {
            let hand = with(hwnd, |u| u.hover.is_some()).unwrap_or(false);
            SetCursor(LoadCursorW(None, if hand { IDC_HAND } else { IDC_ARROW }).ok());
            LRESULT(1)
        }
        WM_MOUSEMOVE => {
            let h = hit(hwnd, lparam_xy(lp));
            if with(hwnd, |u| std::mem::replace(&mut u.hover, h) != h) == Some(true) {
                redraw(hwnd);
            }
            let mut t = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
            let _ = TrackMouseEvent(&mut t);
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            with(hwnd, |u| u.hover = None);
            redraw(hwnd);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            match hit(hwnd, lparam_xy(lp)) {
                Some(i) => click(hwnd, i),
                None => stop_recording(hwnd),
            }
            LRESULT(0)
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk = wp.0 as u32;
            // PrtSc は放したときにしか来ないので、そこで受ける
            if vk != VK_SNAPSHOT.0 as u32 && record_key(hwnd, vk) {
                return LRESULT(0);
            }
            match VIRTUAL_KEY(vk as u16) {
                VK_ESCAPE => {
                    let _ = DestroyWindow(hwnd);
                    LRESULT(0)
                }
                VK_RETURN => {
                    save(hwnd);
                    LRESULT(0)
                }
                _ => DefWindowProcW(hwnd, msg, wp, lp),
            }
        }
        WM_KEYUP | WM_SYSKEYUP => {
            let vk = wp.0 as u32;
            if with(hwnd, |u| u.recording.is_some()) == Some(true) {
                if vk == VK_SNAPSHOT.0 as u32 {
                    record_key(hwnd, vk);
                } else if hotkey::is_modifier_vk(vk) {
                    with(hwnd, |u| u.rec_mods = current_mods());
                    redraw(hwnd);
                }
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        // 待っている間は Alt でメニューに入ったり、音が鳴ったりしないように
        WM_SYSCHAR | WM_CHAR if with(hwnd, |u| u.recording.is_some()) == Some(true) => LRESULT(0),
        WM_SYSCOMMAND if (wp.0 & 0xfff0) as u32 == SC_KEYMENU && with(hwnd, |u| u.recording.is_some()) == Some(true) => LRESULT(0),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            if let Some(c) = cell(hwnd) {
                if let Ok(u) = c.try_borrow() {
                    paint(hwnd, hdc, &u);
                }
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe fn paint(hwnd: HWND, hdc: HDC, s: &Ui) {
    let mut c = RECT::default();
    let _ = GetClientRect(hwnd, &mut c);
    let (cw, ch) = (c.right.max(1), c.bottom.max(1));
    let back = CreateCompatibleDC(Some(hdc));
    let bmp = CreateCompatibleBitmap(hdc, cw, ch);
    let old_bmp = SelectObject(back, bmp.into());
    fill(back, c, cr(C_BAR));
    let f = |v: i32| v as f32;
    let uf = |v: f32| v * s.dpi as f32 / 96.0;
    let rf = |r: RECT| (f(r.left), f(r.top), f(r.right - r.left), f(r.bottom - r.top));
    let (dir, change, open) = s.dir_row(back);
    let (cancel, save) = s.footer(back);
    let hov = |i: Item| s.hover == Some(i);
    {
        let g = G::new(back);
        // キーの欄
        for i in 0..KEYS {
            let (x, y, w, h) = rf(s.key_field(i));
            g.fill_round(x, y, w, h, uf(8.0), argb(C_FIELD));
            if s.recording == Some(i) {
                g.stroke_round(x + uf(0.75), y + uf(0.75), w - uf(1.5), h - uf(1.5), uf(8.0), argb(C_FG), uf(1.5));
            } else {
                g.stroke_round(x + 0.5, y + 0.5, w - 1.0, h - 1.0, uf(8.0), argb(if hov(Item::Key(i)) { 0x4a4a4a } else { C_FIELD_LINE }), 1.0);
            }
        }
        // 保存先の欄とボタン
        let (x, y, w, h) = rf(dir);
        g.fill_round(x, y, w, h, uf(8.0), argb(C_FIELD));
        g.stroke_round(x + 0.5, y + 0.5, w - 1.0, h - 1.0, uf(8.0), argb(C_FIELD_LINE), 1.0);
        g.icon(Icon::Folder, x + uf(12.0), y + (h - uf(18.0)) / 2.0, uf(18.0), argb(C_MUTED), uf(1.6));
        for (i, r) in [(Item::Change, change), (Item::Open, open), (Item::Cancel, cancel)] {
            let (x, y, w, h) = rf(r);
            if i == Item::Cancel {
                if hov(i) {
                    g.fill_round(x, y, w, h, uf(6.0), argb(C_HOVER));
                }
                g.stroke_round(x + 0.5, y + 0.5, w - 1.0, h - 1.0, uf(6.0), argb(C_FIELD_LINE), 1.0);
            } else {
                g.fill_round(x, y, w, h, uf(6.0), argb(if hov(i) { C_SAVE_HOVER } else { C_SAVE }));
            }
        }
        let (x, y, w, h) = rf(save);
        g.fill_round(x, y, w, h, uf(6.0), argb(if hov(Item::Save) { C_SAVE_HOVER } else { C_SAVE }));
        // スイッチ
        for (i, &on) in s.on.iter().enumerate() {
            let (x, y, w, h) = rf(s.switch(i));
            g.fill_round(x, y, w, h, h / 2.0, argb(if on { C_FG } else { C_SAVE }));
            let k = h - uf(6.0);
            let kx = if on { x + w - uf(3.0) - k } else { x + uf(3.0) };
            g.fill_round(kx, y + uf(3.0), k, k, k / 2.0, argb(if on { C_BAR } else { C_MUTED }));
        }
        // 区切りの線
        g.fill_round(0.0, f(s.divider_y()), f(cw), 1.0, 0.0, argb(C_LINE));
    }

    SetBkMode(back, TRANSPARENT);
    let label = |y: i32, t: &str| text(back, s.font_small, C_MUTED, t, RECT { left: s.u(PAD), top: y, right: cw, bottom: y + s.u(18) }, DT_LEFT);
    for (i, k) in s.draft.keys().iter().enumerate() {
        label(s.key_label_y(i), KEY_LABELS[i]);
        let key = s.key_field(i);
        let inner = RECT { left: key.left + s.u(16), right: key.right - s.u(16), ..key };
        if s.recording == Some(i) {
            let t = if s.rec_mods == 0 { "キーを押してください".to_string() } else { hotkey::pretty_mods(s.rec_mods) };
            text(back, s.font_key, if s.rec_mods == 0 { C_MUTED } else { C_FG }, &t, inner, DT_LEFT);
            text(back, s.font_small, C_MUTED, "Esc でやめる", inner, DT_RIGHT);
        } else {
            text(back, s.font_key, C_FG, &k.pretty(), inner, DT_LEFT);
            text(back, s.font_small, C_MUTED, "クリックして変える", inner, DT_RIGHT);
        }
    }
    // 1 行目は、エラーがあればエラー
    match &s.key_error {
        Some(e) => text(back, s.font_small, C_ERROR, e, s.note_line(0), DT_LEFT | DT_END_ELLIPSIS),
        None => text(back, s.font_small, C_MUTED, "録画中は、動画のキーのどちらを押しても録画が止まる", s.note_line(0), DT_LEFT | DT_END_ELLIPSIS),
    }
    text(back, s.font_small, C_MUTED, "英字・数字・Space には Ctrl・Alt・Win のどれかを組み合わせる", s.note_line(1), DT_LEFT | DT_END_ELLIPSIS);

    label(s.dir_label_y(), "保存先");
    let dir_text = RECT { left: dir.left + s.u(12) + s.u(18) + s.u(10), right: dir.right - s.u(12), ..dir };
    text(back, s.font, C_FG, &s.draft.save_dir.to_string_lossy(), dir_text, DT_LEFT | DT_PATH_ELLIPSIS);
    text(back, s.font, C_FG, "変更…", change, DT_CENTER);
    text(back, s.font, C_FG, "開く", open, DT_CENTER);

    for (i, name) in SWITCHES.iter().enumerate() {
        let row = s.switch_row(i);
        text(back, s.font, C_FG, name, row, DT_LEFT);
        text(back, s.font_small, C_MUTED, if s.on[i] { "オン" } else { "オフ" }, RECT { right: s.switch(i).left - s.u(10), ..row }, DT_RIGHT);
    }

    let (cancel_r, save_r) = (cancel, save);
    match &s.error {
        Some(e) => text(back, s.font_small, C_ERROR, e, RECT { left: s.u(PAD), top: cancel_r.top, right: cancel_r.left - s.u(12), bottom: cancel_r.bottom }, DT_LEFT | DT_END_ELLIPSIS),
        None => text(back, s.font_small, C_DISABLED + 0x101010, &format!("screen-capture {}", env!("CARGO_PKG_VERSION")), RECT { left: s.u(PAD), top: cancel_r.top, right: cancel_r.left, bottom: cancel_r.bottom }, DT_LEFT),
    }
    text(back, s.font, C_FG, "キャンセル", cancel_r, DT_CENTER);
    text(back, s.font_bold, 0xffffff, "保存", save_r, DT_CENTER);

    let _ = BitBlt(hdc, 0, 0, cw, ch, Some(back), 0, 0, SRCCOPY);
    SelectObject(back, old_bmp);
    let _ = DeleteObject(bmp.into());
    let _ = DeleteDC(back);
}

pub fn register_class() {
    win::register_class(CLASS, Some(proc_));
}

/// 設定画面を開く。開いていれば前に出す
pub fn open() {
    let cur = WINDOW.with(|w| w.get());
    if cur != 0 {
        win::bring_to_front(HWND(cur as *mut _));
        return;
    }
    let settings = app::current_settings();
    unsafe {
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(mon, &mut mi);
        let (mut dpi, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dpi, &mut dy);
        let mut ui = Ui {
            draft: settings,
            on: [autostart::is_enabled(), context_menu::is_enabled()],
            recording: None,
            rec_mods: 0,
            key_error: None,
            error: None,
            hover: None,
            dpi,
            font: HFONT::default(),
            font_bold: HFONT::default(),
            font_small: HFONT::default(),
            font_key: HFONT::default(),
        };
        ui.set_dpi(dpi);
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        let mut r = RECT { left: 0, top: 0, right: ui.u(W), bottom: ui.client_h() };
        let _ = AdjustWindowRectExForDpi(&mut r, style, false, WINDOW_EX_STYLE(0), dpi);
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        let work = mi.rcWork;
        let (x, y) = (work.left + (work.right - work.left - w) / 2, work.top + (work.bottom - work.top - h) / 2);
        let Ok(hwnd) = CreateWindowExW(WINDOW_EX_STYLE(0), CLASS, w!("screen-capture の設定"), style, x, y, w, h, None, None, GetModuleHandleW(None).ok().map(|m| m.into()), None) else {
            return;
        };
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(Box::new(RefCell::new(ui))) as isize);
        WINDOW.with(|w| w.set(hwnd.0 as isize));
        // タイトルの段も黒く
        win::dark_frame(hwnd);
        let caption = cr(C_BAR);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_CAPTION_COLOR, &caption as *const _ as *const _, 4);
        let _ = ShowWindow(hwnd, SW_SHOW);
        win::bring_to_front(hwnd);
    }
}
