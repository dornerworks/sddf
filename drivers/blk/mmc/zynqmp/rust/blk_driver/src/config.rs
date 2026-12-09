//
// Copyright 2026, DornerWorks
//
// SPDX-License-Identifier: BSD-2-Clause
//

use sddf_sys::{blk_driver_config_t, device_resources_t};

pub mod log {
    use sel4_logging::{LevelFilter, Logger, LoggerBuilder};
    use sel4_microkit::debug_print;

    const LOG_LEVEL: LevelFilter = LevelFilter::Warn;

    pub static LOGGER: Logger = LoggerBuilder::const_default()
        .level_filter(LOG_LEVEL)
        .write(|s| debug_print!("{}", s))
        .build();
}

#[unsafe(no_mangle)]
#[unsafe(link_section = ".blk_driver_config")]
pub static mut BLK_DRIVER_CONFIG: blk_driver_config_t = unsafe { core::mem::zeroed() };

#[unsafe(no_mangle)]
#[unsafe(link_section = ".device_resources")]
pub static mut DEVICE_RESOURCES: device_resources_t = unsafe { core::mem::zeroed() };
