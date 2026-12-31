//! What a test needs to take the whole way to a graphics card on a machine
//! that has none. Only a build with the feature `testing` has it, and it does
//! nothing until one of its variables is set.

use std::path::Path;
use std::sync::atomic::Ordering;

use super::card::{ListedDevice, WEBGPU_PROVIDER};
use super::gpu::{AddOn, CARD_GATE, CardGate, Checked, Output};
use super::runtime::{Runtime, adapter_use};
use crate::device::CpuReason;

/// With the value `1` the software adapter of Windows counts as a dedicated
/// card in the first place.
pub const ACCEPT_SOFTWARE_ENV: &str = "CRYSTALLINE_TEST_GPU_ACCEPT_SOFTWARE";

/// With the value `1` Developer Mode reads as off. It lets a test see what
/// the plug-in does with it on: it ends the process.
pub const SKIP_DEVELOPER_MODE_ENV: &str = "CRYSTALLINE_TEST_GPU_SKIP_DEVELOPER_MODE";

/// The plug-in's own switch to list the software adapter. It lists it as
/// something the processor does and not as a card.
const PLUGIN_ACCEPTS_SOFTWARE_ENV: &str = "ORT_WEBGPU_EP_ALLOW_SOFTWARE_ADAPTER";

/// How far a logit of the contradiction model on a card may be from its
/// reference.
pub const LOGIT_LIMIT: f32 = super::parity::CARD_LOGIT_LIMIT;

fn is_set(name: &str) -> bool {
    std::env::var(name).is_ok_and(|value| value == "1")
}

pub(crate) fn skips_developer_mode() -> bool {
    is_set(SKIP_DEVELOPER_MODE_ENV)
}

/// Call this before the load: the plug-in reads its switch from then on.
pub(crate) fn before_the_load() {
    #[cfg(windows)]
    if is_set(ACCEPT_SOFTWARE_ENV) {
        super::win::set_variable(PLUGIN_ACCEPTS_SOFTWARE_ENV, "1");
    }
    #[cfg(not(windows))]
    let _ = PLUGIN_ACCEPTS_SOFTWARE_ENV;
}

/// The device as the list has it, or as a dedicated card when it is the
/// software adapter and [`ACCEPT_SOFTWARE_ENV`] is set. Its number is the one
/// Windows has for it, so every check after the choice runs unchanged.
pub(crate) fn listed(mut device: ListedDevice) -> ListedDevice {
    let is_software =
        device.provider == WEBGPU_PROVIDER && device.library_path.is_some() && !device.is_gpu;
    if !is_software || !is_set(ACCEPT_SOFTWARE_ENV) {
        return device;
    }
    let adapters = adapter_use().unwrap_or_default();
    if let Some(adapter) = adapters.iter().find(|adapter| adapter.software) {
        device.is_gpu = true;
        for (key, value) in [
            ("Description", adapter.name.clone()),
            ("LUID", adapter.luid.to_string()),
            ("Discrete", "1".to_string()),
            ("DxgiHighPerformanceIndex", "0".to_string()),
        ] {
            device.facts.insert(key.to_string(), value);
        }
    }
    device
}

/// Makes this test process count as the daemon, the only one that may use the
/// graphics card.
pub fn count_as_the_daemon() {
    super::CARD_ALLOWED.store(true, Ordering::Relaxed);
}

/// Runs a model once with the input `input_ids` on the card, with the gate and
/// every check that a real model has, and lets it go again.
///
/// `then` runs while the model is still on the card.
pub fn run_on_the_card(
    runtime: &Runtime,
    file: &Path,
    ids: &[i64],
    rows: usize,
    then: impl FnOnce(),
) -> Result<Output, CpuReason> {
    let addon: &dyn AddOn = runtime;
    let open = match CARD_GATE.open(addon, 0) {
        CardGate::Open(open) => open.ask_again(addon)?,
        CardGate::Closed(reason) => return Err(reason),
    };
    let len = ids.len() / rows;
    let mask = vec![1; ids.len()];
    let mut output = Output::default();
    let model = open.load(addon, "test model", file, |model| {
        output = model
            .run(ids, &mask, None, rows, len)
            .map_err(|why| crate::IndexError::Device(CpuReason::Fallback(why)))?;
        Ok(Checked {
            model,
            difference: 0.0,
            wrong: None,
        })
    })?;
    then();
    drop(model);
    Ok(output)
}
