use windows::core::{Result, HRESULT};
use windows::Win32::Media::Audio::{eConsole, eRender, IMMDeviceEnumerator, MMDeviceEnumerator};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_APARTMENTTHREADED,
};

// Each query owns its COM initialization and interfaces on the calling thread.
// PortAudio may also initialize COM on that thread; successful S_FALSE calls
// still need a matching CoUninitialize.
struct ComApartment;

impl Drop for ComApartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

pub fn default_endpoint() -> Result<Option<String>> {
    unsafe {
        let initialized = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        // RPC_E_CHANGED_MODE means the thread already has a different COM
        // apartment. Query in that apartment without uninitializing its owner.
        let _apartment = if initialized == HRESULT(0x80010106_u32 as i32) {
            None
        } else {
            initialized.ok()?;
            Some(ComApartment)
        };
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = match enumerator.GetDefaultAudioEndpoint(eRender, eConsole) {
            Ok(device) => device,
            // HRESULT_FROM_WIN32(ERROR_NOT_FOUND): no default endpoint exists.
            Err(error) if error.code() == HRESULT(0x80070490_u32 as i32) => return Ok(None),
            Err(error) => return Err(error),
        };
        let id = device.GetId()?;
        let result = id.to_string();
        CoTaskMemFree(Some(id.0.cast()));
        Ok(Some(result?))
    }
}
