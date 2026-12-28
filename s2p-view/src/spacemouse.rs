//! 3D mice by 3Dconnexion. Windows passes on what the device reports, so this
//! needs none of the maker's files and works with or without their driver.

use glam::DVec3;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Sideways movement and turning of the cap, from -1 to 1 for each direction.
/// As seen on the screen: x to the right, y up, z toward the person. Turning
/// is counterclockwise about these.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Motion {
    pub shift: DVec3,
    pub turn: DVec3,
}

impl Motion {
    pub fn is_still(&self) -> bool {
        self.shift == DVec3::ZERO && self.turn == DVec3::ZERO
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Fit,
    Top,
    Front,
    Right,
    Perspective,
}

/// Part of what a device reports. Older ones send shift and turn separately.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Report {
    Shift([i16; 3]),
    Turn([i16; 3]),
    Both([i16; 3], [i16; 3]),
    /// One bit for each button that is down.
    Buttons(u32),
}

/// Most that the cap reports in any direction.
const FULL: f64 = 350.0;
/// The cap never rests at exactly zero.
const DEAD: f64 = 0.03;
/// A cap that is held keeps reporting. Silence means it was let go, or the
/// device was switched off.
const SILENCE: Duration = Duration::from_millis(400);

const MAKER: u32 = 0x256f;
/// Older devices have Logitech's number.
const LOGITECH: u32 = 0x046d;
/// Old devices whose buttons are numbered in other ways.
const OTHER_BUTTONS: [u32; 5] = [0xc603, 0xc605, 0xc623, 0xc625, 0xc627];

fn is_ours(maker: u32, product: u32) -> bool {
    match maker {
        MAKER => true,
        LOGITECH => (0xc600..=0xc6ff).contains(&product),
        _ => false,
    }
}

fn decode(report: &[u8]) -> Option<Report> {
    let (id, data) = report.split_first()?;
    let three = |from: usize| -> Option<[i16; 3]> {
        let mut out = [0; 3];
        for (i, v) in out.iter_mut().enumerate() {
            let at = from + 2 * i;
            *v = i16::from_le_bytes(data.get(at..at + 2)?.try_into().ok()?);
        }
        Some(out)
    };
    match id {
        1 => Some(match three(6) {
            Some(turn) => Report::Both(three(0)?, turn),
            None => Report::Shift(three(0)?),
        }),
        2 => Some(Report::Turn(three(0)?)),
        3 => {
            let bytes = data.iter().take(4).enumerate();
            let bits = bytes.fold(0, |sum, (i, b)| sum | u32::from(*b) << (8 * i));
            Some(Report::Buttons(bits))
        }
        // Newer devices list the numbers of the buttons, counted from one.
        0x1c => {
            let (numbers, _) = data.as_chunks();
            let numbers = numbers.iter().map(|b| u32::from(u16::from_le_bytes(*b)));
            let bits = numbers.filter(|n| (1..=32).contains(n));
            Some(Report::Buttons(bits.fold(0, |sum, n| sum | 1 << (n - 1))))
        }
        _ => None,
    }
}

/// From the directions of the device, which are right, toward the person and
/// down.
fn on_screen([x, y, z]: [i16; 3]) -> DVec3 {
    let one = |v: i16| {
        let v = (f64::from(v) / FULL).clamp(-1.0, 1.0);
        let over = (v.abs() - DEAD).max(0.0) / (1.0 - DEAD);
        // Gentle near the middle, for small corrections.
        over.powf(1.6).copysign(v)
    };
    let zero_is_plain = |v: f64| if v == 0.0 { 0.0 } else { v };
    DVec3::new(one(x), -one(z), one(y)).map(zero_is_plain)
}

fn button(bit: u32) -> Option<Button> {
    match bit {
        1 => Some(Button::Fit),
        2 => Some(Button::Top),
        4 => Some(Button::Right),
        5 => Some(Button::Front),
        10 => Some(Button::Perspective),
        _ => None,
    }
}

#[derive(Default)]
struct State {
    connected: bool,
    shift: [i16; 3],
    turn: [i16; 3],
    reported: Option<Instant>,
    down: u32,
    pressed: Vec<Button>,
}

type Shared = Arc<Mutex<State>>;

fn lock(state: &Shared) -> MutexGuard<'_, State> {
    // Every change leaves the state valid, even if a thread panicked.
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Takes in what a device sent. True if the window has something to do.
fn take(state: &Shared, product: u32, bytes: &[u8]) -> bool {
    let Some(report) = decode(bytes) else {
        return false;
    };
    let mut s = lock(state);
    s.connected = true;
    if let Report::Buttons(bits) = report {
        let new = bits & !s.down;
        s.down = bits;
        if !OTHER_BUTTONS.contains(&product) {
            let new = (0..32).filter(|b| new >> b & 1 == 1).filter_map(button);
            s.pressed.extend(new);
        }
        return !s.pressed.is_empty();
    }
    match report {
        Report::Shift(v) => s.shift = v,
        Report::Turn(v) => s.turn = v,
        Report::Both(v, w) => (s.shift, s.turn) = (v, w),
        Report::Buttons(_) => {}
    }
    s.reported = Some(Instant::now());
    true
}

/// Follows all 3D mice connected to the computer, also later ones.
pub struct SpaceMouse {
    state: Shared,
    /// Ends with the viewer.
    #[cfg(windows)]
    _listener: listen::Listener,
}

impl SpaceMouse {
    /// `wake` is called whenever there is something new.
    pub fn start(wake: impl Fn() + Send + 'static) -> Self {
        let state = Shared::default();
        Self {
            #[cfg(windows)]
            _listener: listen::Listener::start(state.clone(), wake),
            state,
        }
    }

    pub fn is_connected(&self) -> bool {
        lock(&self.state).connected
    }

    /// Where the cap is held right now.
    pub fn motion(&self) -> Motion {
        let s = lock(&self.state);
        if s.reported.is_none_or(|t| t.elapsed() > SILENCE) {
            return Motion::default();
        }
        Motion {
            shift: on_screen(s.shift),
            turn: on_screen(s.turn),
        }
    }

    /// Whether the cap was moved a moment ago. The maker's driver then also
    /// turns a mouse wheel for programs it does not know.
    pub fn is_in_use(&self) -> bool {
        lock(&self.state)
            .reported
            .is_some_and(|t| t.elapsed() < SILENCE)
    }

    /// Buttons pressed since the last call.
    pub fn pressed(&self) -> Vec<Button> {
        std::mem::take(&mut lock(&self.state).pressed)
    }

    /// Acts as if a device had sent this report.
    pub fn report(&self, bytes: &[u8]) {
        take(&self.state, 0, bytes);
    }
}

#[cfg(windows)]
mod listen {
    use super::{is_ours, lock, take, Shared};
    use std::sync::mpsc::{channel, Receiver, Sender};
    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, WPARAM};
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::Input::{
        GetRawInputData, GetRawInputDeviceInfoW, GetRawInputDeviceList, RegisterRawInputDevices,
        HRAWINPUT, RAWINPUTDEVICE, RAWINPUTDEVICELIST, RAWINPUTHEADER, RIDEV_DEVNOTIFY,
        RIDEV_INPUTSINK, RIDI_DEVICEINFO, RID_DEVICE_INFO, RID_INPUT, RIM_TYPEHID,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, GetMessageW, PostThreadMessageW,
        HWND_MESSAGE, MSG, WINDOW_EX_STYLE, WINDOW_STYLE, WM_INPUT, WM_INPUT_DEVICE_CHANGE,
        WM_QUIT,
    };

    /// Generic desktop controls, and of those the ones with several axes.
    const DESKTOP: u16 = 1;
    const MULTI_AXIS: u16 = 8;

    /// A thread with a window that nobody sees, which gets the reports.
    pub struct Listener {
        thread: Receiver<u32>,
    }

    impl Listener {
        pub fn start(state: Shared, wake: impl Fn() + Send + 'static) -> Self {
            let (send, thread) = channel();
            std::thread::spawn(move || {
                // Without 3D mouse, the viewer still works.
                let _ = listen(&state, &wake, send);
            });
            Self { thread }
        }
    }

    impl Drop for Listener {
        fn drop(&mut self) {
            if let Ok(id) = self.thread.recv() {
                // SAFETY: only posts a message. If the thread has ended, this
                // fails and nothing needs to be done.
                let _ = unsafe { PostThreadMessageW(id, WM_QUIT, WPARAM(0), LPARAM(0)) };
            }
        }
    }

    fn listen(state: &Shared, wake: &dyn Fn(), thread: Sender<u32>) -> windows::core::Result<()> {
        // SAFETY: the window is made, used and removed by this thread. Its
        // class is one that Windows always has.
        let window = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )?
        };
        // Only now can the thread be sent messages, such as the one to end.
        // SAFETY: has no arguments and can not fail.
        let _ = thread.send(unsafe { GetCurrentThreadId() });
        let done = follow(window, state, wake);
        // SAFETY: made above by this thread.
        let _ = unsafe { DestroyWindow(window) };
        done
    }

    fn follow(window: HWND, state: &Shared, wake: &dyn Fn()) -> windows::core::Result<()> {
        let wanted = RAWINPUTDEVICE {
            usUsagePage: DESKTOP,
            usUsage: MULTI_AXIS,
            // The unseen window never has the focus. Whether the viewer has it
            // is checked before anything moves.
            dwFlags: RIDEV_INPUTSINK | RIDEV_DEVNOTIFY,
            hwndTarget: window,
        };
        // SAFETY: the size is that of the structure passed.
        unsafe { RegisterRawInputDevices(&[wanted], size_of::<RAWINPUTDEVICE>() as u32)? };
        lock(state).connected = any_connected();
        wake();
        let mut message = MSG::default();
        // SAFETY: the pointer is to a local that outlives the call. The result
        // is 0 for the end and -1 for an error.
        while unsafe { GetMessageW(&mut message, None, 0, 0) }.0 > 0 {
            match message.message {
                WM_INPUT => {
                    if let Some(input) = read(HRAWINPUT(message.lParam.0 as _)) {
                        let mut news = false;
                        for report in input.reports() {
                            news |= take(state, input.product, report);
                        }
                        if news {
                            wake();
                        }
                    }
                }
                WM_INPUT_DEVICE_CHANGE => {
                    let connected = any_connected();
                    lock(state).connected = connected;
                    wake();
                }
                _ => {}
            }
            // SAFETY: passes on what was just received; Windows frees the
            // input there.
            unsafe { DefWindowProcW(window, message.message, message.wParam, message.lParam) };
        }
        Ok(())
    }

    struct Input {
        product: u32,
        bytes: Vec<u8>,
        size: usize,
    }

    impl Input {
        fn reports(&self) -> impl Iterator<Item = &[u8]> {
            self.bytes.chunks_exact(self.size)
        }
    }

    /// One or more reports of a 3D mouse.
    fn read(input: HRAWINPUT) -> Option<Input> {
        const HEAD: usize = size_of::<RAWINPUTHEADER>();
        let mut size = 0;
        // SAFETY: asks only for the size.
        unsafe { GetRawInputData(input, RID_INPUT, None, &mut size, HEAD as u32) };
        // Aligned like the structure that Windows writes.
        let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
        let to = buffer.as_mut_ptr().cast();
        // SAFETY: the buffer has at least the size that is passed.
        let got = unsafe { GetRawInputData(input, RID_INPUT, Some(to), &mut size, HEAD as u32) };
        if got == u32::MAX || (got as usize) < HEAD + 8 {
            return None;
        }
        // SAFETY: Windows filled in the header, which fits, as checked above.
        let header = unsafe { buffer.as_ptr().cast::<RAWINPUTHEADER>().read() };
        if header.dwType != RIM_TYPEHID.0 {
            return None;
        }
        let product = product(header.hDevice)?;
        let bytes: Vec<u8> = buffer.iter().flat_map(|v| v.to_ne_bytes()).collect();
        // Size of one report and their number, and then the reports.
        let body = bytes.get(HEAD..got as usize)?;
        let number = |at: usize| Some(u32::from_ne_bytes(body.get(at..at + 4)?.try_into().ok()?));
        let (size, count) = (number(0)? as usize, number(4)? as usize);
        let reports = body.get(8..8 + size.checked_mul(count)?)?;
        (size > 0).then(|| Input {
            product,
            bytes: reports.to_vec(),
            size,
        })
    }

    /// The number of the model, if a device is a 3D mouse.
    fn product(device: HANDLE) -> Option<u32> {
        let mut size = size_of::<RID_DEVICE_INFO>() as u32;
        let mut info = RID_DEVICE_INFO {
            cbSize: size,
            ..Default::default()
        };
        let to = (&raw mut info).cast();
        // SAFETY: the structure has the size that is passed.
        let got =
            unsafe { GetRawInputDeviceInfoW(Some(device), RIDI_DEVICEINFO, Some(to), &mut size) };
        if got == u32::MAX || got == 0 || info.dwType != RIM_TYPEHID {
            return None;
        }
        // SAFETY: this is the part that is filled in for this type.
        let hid = unsafe { info.Anonymous.hid };
        let ours = is_ours(hid.dwVendorId, hid.dwProductId)
            && (hid.usUsagePage, hid.usUsage) == (DESKTOP, MULTI_AXIS);
        ours.then_some(hid.dwProductId)
    }

    fn any_connected() -> bool {
        const SIZE: u32 = size_of::<RAWINPUTDEVICELIST>() as u32;
        let mut count = 0;
        // SAFETY: asks only for the number of devices.
        unsafe { GetRawInputDeviceList(None, &mut count, SIZE) };
        let mut list = vec![RAWINPUTDEVICELIST::default(); count as usize];
        // SAFETY: the list has room for the number that is passed.
        let got = unsafe { GetRawInputDeviceList(Some(list.as_mut_ptr()), &mut count, SIZE) };
        // Fails if one was plugged in just now; then there is another message.
        let got = if got == u32::MAX { 0 } else { got as usize };
        list.iter().take(got).any(|d| product(d.hDevice).is_some())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn bytes(id: u8, values: &[i16]) -> Vec<u8> {
        let mut out = vec![id];
        out.extend(values.iter().flat_map(|v| v.to_le_bytes()));
        out
    }

    #[test]
    fn reads_old_and_new_reports() {
        assert_eq!(
            decode(&bytes(1, &[1, -2, 350])),
            Some(Report::Shift([1, -2, 350]))
        );
        assert_eq!(decode(&bytes(2, &[4, 5, 6])), Some(Report::Turn([4, 5, 6])));
        assert_eq!(
            decode(&bytes(1, &[1, 2, 3, 4, 5, 6])),
            Some(Report::Both([1, 2, 3], [4, 5, 6]))
        );
        assert_eq!(decode(&[3, 2, 0]), Some(Report::Buttons(2)));
        assert_eq!(decode(&[3, 0, 0, 0, 128]), Some(Report::Buttons(1 << 31)));
        // Buttons 2 and 3 as numbers.
        assert_eq!(
            decode(&bytes(0x1c, &[2, 3, 0, 0])),
            Some(Report::Buttons(6))
        );
        // Battery level, and reports that were cut off.
        for bad in [&[0x17, 90][..], &[1, 2, 3], &[]] {
            assert_eq!(decode(bad), None);
        }
    }

    #[test]
    fn directions_are_as_seen_on_the_screen() {
        assert_eq!(on_screen([350, 0, 0]), DVec3::X);
        // Pressed down.
        assert_eq!(on_screen([0, 0, 350]), DVec3::NEG_Y);
        // Pulled toward the person.
        assert_eq!(on_screen([0, 350, 0]), DVec3::Z);
        // A resting cap, and one pushed beyond its range.
        assert_eq!(on_screen([5, -8, 3]), DVec3::ZERO);
        assert_eq!(on_screen([-500, 0, 0]), DVec3::NEG_X);
        // Half way is less than half as fast.
        let half = on_screen([175, 0, 0]).x;
        assert!((0.2..0.45).contains(&half), "{half}");
    }

    #[test]
    fn a_button_counts_once_per_press() {
        let state = Shared::default();
        for _ in 0..3 {
            take(&state, 0xc652, &[3, 2, 0]);
        }
        take(&state, 0xc652, &[3, 0, 0]);
        take(&state, 0xc652, &[3, 2, 0]);
        // The same bit is something else on this one.
        take(&state, 0xc627, &[3, 6, 0]);
        assert_eq!(lock(&state).pressed, [Button::Fit, Button::Fit]);
    }

    #[test]
    fn a_silent_cap_stops() {
        let state = Shared::default();
        assert!(take(&state, 0, &bytes(1, &[350, 0, 0, 0, 0, 0])));
        lock(&state).reported = Instant::now().checked_sub(SILENCE * 2);
        let mouse = SpaceMouse {
            _listener: listen::Listener::start(Shared::default(), || ()),
            state,
        };
        assert!(mouse.motion().is_still() && !mouse.is_in_use());
        mouse.report(&bytes(1, &[350, 0, 0, 0, 0, 0]));
        assert_eq!(mouse.motion().shift, DVec3::X);
        assert!(mouse.is_in_use() && mouse.is_connected());
    }

    #[test]
    fn listening_starts_and_ends() {
        let (send, woken) = std::sync::mpsc::channel();
        let mouse = SpaceMouse::start(move || {
            let _ = send.send(());
        });
        // Called once the devices were looked for.
        woken.recv_timeout(Duration::from_secs(5)).unwrap();
        println!("3D mouse connected: {}", mouse.is_connected());
        drop(mouse);
        // The thread has ended when nobody can call any more.
        while woken.recv_timeout(Duration::from_secs(5)).is_ok() {}
        assert_eq!(
            woken.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Disconnected)
        );
    }

    #[test]
    fn only_3d_mice_are_followed() {
        assert!(is_ours(0x256f, 0xc652) && is_ours(0x046d, 0xc626));
        // A keyboard and a mouse by Logitech.
        assert!(!is_ours(0x046d, 0xc31c) && !is_ours(0x046d, 0xc52b));
        assert!(!is_ours(0x045e, 0xc626));
    }
}
