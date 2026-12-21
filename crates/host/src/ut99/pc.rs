//! What this PC's display runs at, read once at install so [`super::tune`]
//! can write values that fit the machine into the game's ini.
//!
//! The probe is split in two: a small Windows-only part that only asks the
//! system, and a pure part that decides what the answer means, which is
//! tested on every platform. A probe that fails, or runs anywhere but
//! Windows (Wine included, which is Windows to the launcher), answers `None`,
//! and the preset's value stays.
//!
//! Display ([`display`]): the primary display's current mode, from
//! `EnumDisplaySettingsW`, and the highest refresh rate it offers at that
//! resolution, from the same call's mode list ([`choose_display`]).
//!
//! The sound output rate is deliberately not probed: the only way to read it
//! without COM is the registry, and this launcher's UT99 code reads no
//! registry. The preset's `OutputRate=44100Hz` stays for
//! everyone; the game's sound library resamples when a device runs at
//! another rate.

use serde::Serialize;

/// One display mode: a resolution and a refresh rate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisplayMode {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Refresh rate in Hz. Windows reports 0 or 1 for "the hardware's
    /// default", which says nothing about the rate.
    pub hz: u32,
}

/// The primary display as the tab and the install see it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Display {
    /// Desktop width in pixels.
    pub width: u32,
    /// Desktop height in pixels.
    pub height: u32,
    /// The desktop's current refresh rate in Hz; 0 when Windows does not
    /// say.
    pub current_hz: u32,
    /// The highest refresh rate the display offers at the desktop
    /// resolution, in Hz; 0 when no rate is known.
    pub max_hz: u32,
}

/// What [`display`] reports, from the desktop's `current` mode and every
/// mode the display offers (`modes`, possibly empty). `None` when the
/// desktop has no size.
#[must_use]
pub fn choose_display(current: DisplayMode, modes: &[DisplayMode]) -> Option<Display> {
    if current.width == 0 || current.height == 0 {
        return None;
    }
    let rate = |hz: u32| if hz > 1 { hz } else { 0 };
    let max_hz = modes
        .iter()
        .filter(|m| m.width == current.width && m.height == current.height)
        .map(|m| rate(m.hz))
        .fold(rate(current.hz), u32::max);
    Some(Display {
        width: current.width,
        height: current.height,
        current_hz: rate(current.hz),
        max_hz,
    })
}

/// The primary display's desktop mode and the highest refresh rate it
/// offers at that resolution. `None` off Windows and when Windows can't say.
#[must_use]
pub fn display() -> Option<Display> {
    #[cfg(windows)]
    {
        let (current, modes) = primary_display_modes()?;
        choose_display(current, &modes)
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Most modes read from one display; a real one lists a few hundred.
#[cfg(windows)]
const MAX_MODES: u32 = 4096;

/// Most display devices looked through for the primary one.
#[cfg(windows)]
const MAX_DEVICES: u32 = 64;

/// The primary display's current mode and every mode it offers in the
/// current orientation.
///
/// The display is found with `EnumDisplayDevicesW` (the device flagged
/// `DISPLAY_DEVICE_PRIMARY_DEVICE`); its modes are read with
/// `EnumDisplaySettingsW`, first `ENUM_CURRENT_SETTINGS`, then by index
/// until the call fails.
///
/// Sound because every call gets only pointers to locals that outlive it:
/// `DISPLAY_DEVICEW` and `DEVMODEW` are plain structs, zeroed, with their size
/// field (`cb`, `dmSize`) set as both functions require, and the functions
/// write only within that size. The device name handed back in is the
/// `DeviceName` array the first call filled, with its last element forced to
/// NUL, so it is always a terminated wide string inside its own buffer.
#[cfg(windows)]
#[allow(unsafe_code)]
fn primary_display_modes() -> Option<(DisplayMode, Vec<DisplayMode>)> {
    use windows_sys::Win32::Graphics::Gdi::{
        EnumDisplayDevicesW, EnumDisplaySettingsW, DEVMODEW, DISPLAY_DEVICEW,
        DISPLAY_DEVICE_PRIMARY_DEVICE, ENUM_CURRENT_SETTINGS,
    };

    let mut name = (0..MAX_DEVICES).find_map(|index| {
        let mut device = DISPLAY_DEVICEW {
            cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
            ..DISPLAY_DEVICEW::default()
        };
        // SAFETY: a null device name asks for the adapters; `device` is a
        // local, zeroed, with `cb` set to its size, and the call writes at
        // most that many bytes into it.
        let found = unsafe { EnumDisplayDevicesW(std::ptr::null(), index, &mut device, 0) };
        if found == 0 {
            // Past the last device: stop looking.
            return Some(None);
        }
        (device.StateFlags & DISPLAY_DEVICE_PRIMARY_DEVICE != 0).then_some(Some(device.DeviceName))
    })??;
    if let Some(last) = name.last_mut() {
        *last = 0;
    }

    let mode = |index: u32| {
        let mut dm = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..DEVMODEW::default()
        };
        // SAFETY: `name` is a NUL-terminated wide string in a local array
        // that outlives the call; `dm` is a local, zeroed, with `dmSize` set
        // to its size and `dmDriverExtra` 0, so the call writes only into it.
        let ok = unsafe { EnumDisplaySettingsW(name.as_ptr(), index, &mut dm) };
        (ok != 0).then_some(DisplayMode {
            width: dm.dmPelsWidth,
            height: dm.dmPelsHeight,
            hz: dm.dmDisplayFrequency,
        })
    };
    let current = mode(ENUM_CURRENT_SETTINGS)?;
    let modes = (0..MAX_MODES).map_while(mode).collect();
    Some((current, modes))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(width: u32, height: u32, hz: u32) -> DisplayMode {
        DisplayMode { width, height, hz }
    }

    #[test]
    fn the_highest_rate_at_the_desktop_resolution_counts() {
        let modes = [
            mode(1920, 1080, 60),
            mode(1920, 1080, 144),
            mode(1920, 1080, 240),
            mode(2560, 1440, 360),
            mode(1280, 720, 500),
        ];
        assert_eq!(
            choose_display(mode(1920, 1080, 60), &modes),
            Some(Display {
                width: 1920,
                height: 1080,
                current_hz: 60,
                max_hz: 240
            })
        );
    }

    #[test]
    fn a_display_with_no_mode_list_keeps_its_current_rate() {
        assert_eq!(
            choose_display(mode(3440, 1440, 100), &[]),
            Some(Display {
                width: 3440,
                height: 1440,
                current_hz: 100,
                max_hz: 100
            })
        );
    }

    #[test]
    fn a_hardware_default_rate_is_no_rate() {
        let d = choose_display(mode(1920, 1080, 1), &[mode(1920, 1080, 0)]).unwrap();
        assert_eq!((d.current_hz, d.max_hz), (0, 0));
        let d = choose_display(mode(1920, 1080, 0), &[mode(1920, 1080, 165)]).unwrap();
        assert_eq!((d.current_hz, d.max_hz), (0, 165));
        assert_eq!(choose_display(mode(0, 0, 60), &[]), None);
    }
}
