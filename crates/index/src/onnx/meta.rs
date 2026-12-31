//! What ONNX Runtime says about a device beyond its type and vendor. `ort`
//! has no call for it, so this reads the lists through the C API.

use ort::AsPointer;
use ort::device::Device;

/// The keys and values of one list.
pub(crate) type Pairs = Vec<(String, String)>;

/// Both metadata lists of a device:
/// `(HardwareDevice_Metadata, EpDevice_EpMetadata)`.
pub(crate) fn metadata(device: &Device<'_>) -> (Pairs, Pairs) {
    // SAFETY: a `Device` borrows the environment it came from, so that is
    // alive. `ort` has no call that takes a registered plug-in out again and
    // neither do we, so the plug-in that made the device is still there.
    unsafe { device_metadata(device) }
}

/// Reads both metadata lists of a device.
///
/// # Safety
/// `device` must come from an environment that is still alive, and the
/// plug-in that made the device must still be registered.
unsafe fn device_metadata(device: &Device<'_>) -> (Pairs, Pairs) {
    let api = ort::api();
    let read = |pairs: *const ort::sys::OrtKeyValuePairs| -> Pairs {
        if pairs.is_null() {
            return Vec::new();
        }
        let mut keys = std::ptr::null();
        let mut values = std::ptr::null();
        let mut count = 0usize;
        // SAFETY: `pairs` is not null and owned by the device, which lives as
        // long as the environment. The three out pointers are valid.
        unsafe { (api.GetKeyValuePairs)(pairs, &mut keys, &mut values, &mut count) };
        if keys.is_null() || values.is_null() {
            return Vec::new();
        }
        let text = |p: *const std::ffi::c_char| {
            if p.is_null() {
                String::new()
            } else {
                // SAFETY: the API hands out strings that end with a zero byte.
                unsafe { std::ffi::CStr::from_ptr(p) }
                    .to_string_lossy()
                    .into_owned()
            }
        };
        (0..count)
            // SAFETY: both arrays have `count` entries.
            .map(|i| unsafe { (text(*keys.add(i)), text(*values.add(i))) })
            .collect()
    };
    // SAFETY: the pointers belong to live devices, see above.
    unsafe {
        (
            read((api.HardwareDevice_Metadata)(
                device.hardware_device().ptr(),
            )),
            read((api.EpDevice_EpMetadata)(device.ptr())),
        )
    }
}
