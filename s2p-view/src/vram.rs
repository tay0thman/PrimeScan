//! How much graphics memory there is and how much of it to use.

use windows::core::Interface;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter3, IDXGIFactory1, DXGI_MEMORY_SEGMENT_GROUP_LOCAL,
    DXGI_QUERY_VIDEO_MEMORY_INFO,
};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

pub const GB: u64 = 1 << 30;

/// Cards sold with 8 GB report a little less.
const SMALLEST_CARD: u64 = 7 * GB;
/// System memory left for other programs.
const KEEP_SYSTEM: u64 = 8 * GB;
/// Always allowed, or there would be nothing to see.
const LEAST: u64 = GB;

/// Memory of one graphics card.
pub struct CardMemory {
    adapter: IDXGIAdapter3,
    pub total: u64,
}

impl CardMemory {
    /// Finds a card by the numbers of its maker and model.
    pub fn find(vendor: u32, device: u32) -> Option<Self> {
        // SAFETY: plain calls into Windows; the objects count their own
        // references, and every result is checked.
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
            let adapters = (0..).map_while(|i| factory.EnumAdapters1(i).ok());
            for adapter in adapters {
                let about = adapter.GetDesc1().ok()?;
                if (about.VendorId, about.DeviceId) == (vendor, device) {
                    return Some(Self {
                        adapter: adapter.cast().ok()?,
                        total: about.DedicatedVideoMemory as u64,
                    });
                }
            }
        }
        None
    }

    /// What Windows currently lets this program use. Falls when other
    /// programs, such as Rhino or Revit, need more.
    pub fn available(&self) -> u64 {
        let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        // SAFETY: the pointer is to a local that outlives the call.
        let asked = unsafe {
            self.adapter
                .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info)
        };
        match asked {
            Ok(()) => info.Budget.min(self.total),
            Err(_) => self.total,
        }
    }

    pub fn is_big_enough(&self) -> bool {
        self.total >= SMALLEST_CARD
    }
}

/// What Windows can still promise to programs, in RAM and page file. It sets
/// aside as much for everything on the graphics card, in case it has to move
/// it, so filling a large card could leave too little for other programs.
pub fn system_memory_left() -> u64 {
    let mut status = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: the pointer is to a local with its length filled in.
    match unsafe { GlobalMemoryStatusEx(&mut status) } {
        Ok(()) => status.ullAvailPageFile,
        Err(_) => u64::MAX,
    }
}

/// Bytes of graphics memory the viewer may use. `used` is what it uses now.
pub fn allowance(available: u64, keep_free: u64, used: u64, system_left: u64) -> u64 {
    let card = available.saturating_sub(keep_free);
    let system = system_left.saturating_sub(KEEP_SYSTEM).saturating_add(used);
    card.min(system).max(LEAST)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn four_gigabytes_stay_free() {
        let plenty = 100 * GB;
        assert_eq!(allowance(48 * GB, 4 * GB, 0, plenty), 44 * GB);
        assert_eq!(allowance(8 * GB, 4 * GB, 0, plenty), 4 * GB);
        // Another program took most of the card.
        assert_eq!(allowance(3 * GB, 4 * GB, 0, plenty), GB);
    }

    #[test]
    fn a_large_card_does_not_use_up_the_system() {
        // The limit stays the same while the viewer fills up to it.
        assert_eq!(allowance(48 * GB, 4 * GB, 0, 24 * GB), 16 * GB);
        assert_eq!(allowance(48 * GB, 4 * GB, 10 * GB, 14 * GB), 16 * GB);
        assert_eq!(allowance(48 * GB, 4 * GB, 0, 2 * GB), GB);
    }

    #[test]
    fn windows_answers() {
        assert!((GB..1 << 50).contains(&system_memory_left()));
    }
}
