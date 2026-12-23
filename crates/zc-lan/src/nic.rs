//! The virtual network card, by Wintun (wintun.net, the driver WireGuard
//! uses). It exists only while a [`Wintun`] does.

use std::ffi::c_void;
use std::net::Ipv4Addr;
use std::path::Path;

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_NO_MORE_ITEMS, GetLastError, HANDLE, HMODULE, WAIT_OBJECT_0,
};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    ConvertInterfaceLuidToIndex, CreateUnicastIpAddressEntry, GetIpInterfaceEntry,
    InitializeIpInterfaceEntry, InitializeUnicastIpAddressEntry, MIB_IPINTERFACE_ROW,
    MIB_UNICASTIPADDRESS_ROW, SetIpInterfaceEntry,
};
use windows_sys::Win32::NetworkManagement::Ndis::NET_LUID_LH;
use windows_sys::Win32::Networking::WinSock::{AF_INET, IpDadStatePreferred};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects,
};
use windows_sys::core::GUID;

use crate::service::{os_error, wide};
use crate::{MTU, PREFIX};

/// A network card: the real one, or a stand-in for tests.
pub trait Nic: Send + Sync + 'static {
    /// The next packet this PC sends into the network. Waits for one;
    /// `None` once the card is closed.
    fn next(&self) -> Option<Vec<u8>>;
    /// Hands this PC a packet.
    fn deliver(&self, packet: &[u8]);
    /// Makes `next` return.
    fn close(&self);
}

const NAME: &str = "ZeroCukru LAN";
/// Always the same card to Windows, so it remembers its settings.
const CARD: GUID = GUID::from_u128(0x5b0c8f3e_7a41_4d0b_9c55_2e6d1f7a90c4);
const RING: u32 = 0x40_0000;

type Adapter = *mut c_void;
type Session = *mut c_void;

/// The functions of wintun.dll we use, as wintun.h declares them.
struct Api {
    create: unsafe extern "system" fn(*const u16, *const u16, *const GUID) -> Adapter,
    close: unsafe extern "system" fn(Adapter),
    luid: unsafe extern "system" fn(Adapter, *mut NET_LUID_LH),
    start: unsafe extern "system" fn(Adapter, u32) -> Session,
    end: unsafe extern "system" fn(Session),
    wait_event: unsafe extern "system" fn(Session) -> HANDLE,
    receive: unsafe extern "system" fn(Session, *mut u32) -> *mut u8,
    release: unsafe extern "system" fn(Session, *const u8),
    allocate: unsafe extern "system" fn(Session, u32) -> *mut u8,
    send: unsafe extern "system" fn(Session, *const u8),
    delete_driver: unsafe extern "system" fn() -> i32,
}

impl Api {
    #[allow(clippy::missing_transmute_annotations)] // The fields are typed.
    fn load(dll: &Path) -> Result<Self, String> {
        let path = wide(&dll.to_string_lossy());
        // SAFETY: a full path (never searched for), null-terminated.
        let lib: HMODULE = unsafe {
            LoadLibraryExW(
                path.as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if lib.is_null() {
            return Err(os_error("couldn't load wintun.dll"));
        }
        macro_rules! get {
            ($name:literal) => {{
                // SAFETY: a null-terminated name in a loaded library; the
                // field's type is the one wintun.h gives this function.
                unsafe {
                    let f = GetProcAddress(lib, concat!($name, "\0").as_ptr())
                        .ok_or(concat!("wintun.dll has no ", $name))?;
                    std::mem::transmute(f)
                }
            }};
        }
        Ok(Self {
            create: get!("WintunCreateAdapter"),
            close: get!("WintunCloseAdapter"),
            luid: get!("WintunGetAdapterLUID"),
            start: get!("WintunStartSession"),
            end: get!("WintunEndSession"),
            wait_event: get!("WintunGetReadWaitEvent"),
            receive: get!("WintunReceivePacket"),
            release: get!("WintunReleaseReceivePacket"),
            allocate: get!("WintunAllocateSendPacket"),
            send: get!("WintunSendPacket"),
            delete_driver: get!("WintunDeleteDriver"),
        })
    }
}

/// Takes the driver off this PC, if nothing else uses it.
pub fn delete_driver(dll: &Path) {
    if let Ok(api) = Api::load(dll) {
        // SAFETY: no adapter of ours is open in this process.
        unsafe { (api.delete_driver)() };
    }
}

pub struct Wintun {
    api: Api,
    adapter: Adapter,
    session: Session,
    quit: HANDLE,
    /// How Windows numbers the card.
    pub index: u32,
}

// SAFETY: Wintun's session functions may be called from any thread, and the
// handles are only closed in `drop`, when nobody else has them.
unsafe impl Send for Wintun {}
unsafe impl Sync for Wintun {}

impl Wintun {
    /// Makes the card and gives it `ip`. Needs administrator rights.
    pub fn open(dll: &Path, ip: Ipv4Addr) -> Result<Self, String> {
        let api = Api::load(dll)?;
        let name = wide(NAME);
        // SAFETY: null-terminated strings and a GUID that outlive the call.
        let adapter = unsafe { (api.create)(name.as_ptr(), name.as_ptr(), &CARD) };
        if adapter.is_null() {
            return Err(os_error("couldn't make the network card"));
        }
        // From here on `drop` cleans up.
        let mut me = Self {
            api,
            adapter,
            session: std::ptr::null_mut(),
            quit: std::ptr::null_mut(),
            index: 0,
        };
        me.configure(ip)?;
        // SAFETY: a live adapter; the size is a power of two within limits.
        me.session = unsafe { (me.api.start)(me.adapter, RING) };
        if me.session.is_null() {
            return Err(os_error("couldn't start the network card"));
        }
        // SAFETY: a plain unnamed manual-reset event.
        me.quit = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        if me.quit.is_null() {
            return Err(os_error("couldn't make an event"));
        }
        Ok(me)
    }

    fn configure(&mut self, ip: Ipv4Addr) -> Result<(), String> {
        let failed = |what: &str, code: u32| {
            if code == 0 {
                Ok(())
            } else {
                let e = std::io::Error::from_raw_os_error(code as i32);
                Err(format!("{what}: {e}"))
            }
        };
        // SAFETY: every structure is initialised by its own Windows
        // function first, and the adapter is live.
        unsafe {
            let mut luid: NET_LUID_LH = std::mem::zeroed();
            (self.api.luid)(self.adapter, &mut luid);
            failed(
                "couldn't find the network card",
                ConvertInterfaceLuidToIndex(&luid, &mut self.index),
            )?;
            let mut row: MIB_UNICASTIPADDRESS_ROW = std::mem::zeroed();
            InitializeUnicastIpAddressEntry(&mut row);
            row.InterfaceLuid = luid;
            row.Address.Ipv4.sin_family = AF_INET;
            row.Address.Ipv4.sin_addr.S_un.S_addr = u32::from_ne_bytes(ip.octets());
            row.OnLinkPrefixLength = PREFIX;
            row.DadState = IpDadStatePreferred;
            failed(
                "couldn't set the LAN address",
                CreateUnicastIpAddressEntry(&row),
            )?;
            let mut row: MIB_IPINTERFACE_ROW = std::mem::zeroed();
            InitializeIpInterfaceEntry(&mut row);
            row.Family = AF_INET;
            row.InterfaceLuid = luid;
            failed(
                "couldn't read the card's settings",
                GetIpInterfaceEntry(&mut row),
            )?;
            // Windows sends "to everyone" out of the first card only, and
            // that is how games look for each other. The internet stays
            // where it was: this card has no route there.
            row.UseAutomaticMetric = false;
            row.Metric = 1;
            row.NlMtu = MTU as u32;
            // Windows refuses its own answer back unless this is 0.
            row.SitePrefixLength = 0;
            failed(
                "couldn't change the card's settings",
                SetIpInterfaceEntry(&mut row),
            )
        }
    }
}

impl Nic for Wintun {
    fn next(&self) -> Option<Vec<u8>> {
        // SAFETY: the session is live for as long as `self`; a packet is
        // copied out before it is released.
        unsafe {
            let ready = [self.quit, (self.api.wait_event)(self.session)];
            loop {
                if WaitForMultipleObjects(1, &self.quit, 0, 0) == WAIT_OBJECT_0 {
                    return None;
                }
                let mut size = 0;
                let p = (self.api.receive)(self.session, &mut size);
                if !p.is_null() {
                    let packet = std::slice::from_raw_parts(p, size as usize).to_vec();
                    (self.api.release)(self.session, p);
                    return Some(packet);
                }
                if GetLastError() != ERROR_NO_MORE_ITEMS {
                    return None;
                }
                if WaitForMultipleObjects(2, ready.as_ptr(), 0, INFINITE) != WAIT_OBJECT_0 + 1 {
                    return None;
                }
            }
        }
    }

    fn deliver(&self, packet: &[u8]) {
        // SAFETY: Wintun hands out room for exactly `packet.len()` bytes, or
        // null when its ring is full (then the packet is lost, as on any
        // busy network).
        unsafe {
            let to = (self.api.allocate)(self.session, packet.len() as u32);
            if !to.is_null() {
                std::ptr::copy_nonoverlapping(packet.as_ptr(), to, packet.len());
                (self.api.send)(self.session, to);
            }
        }
    }

    fn close(&self) {
        // SAFETY: our own event, alive as long as `self`.
        unsafe { SetEvent(self.quit) };
    }
}

impl Drop for Wintun {
    fn drop(&mut self) {
        // SAFETY: the last owner; nobody is inside a call any more.
        unsafe {
            if !self.session.is_null() {
                (self.api.end)(self.session);
            }
            (self.api.close)(self.adapter);
            if !self.quit.is_null() {
                CloseHandle(self.quit);
            }
        }
    }
}
