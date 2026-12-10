//
// Copyright 2026, DornerWorks
//
// SPDX-License-Identifier: BSD-2-Clause
//

use sddf_sys::{blk_driver_config_t, device_resources_t, timer_client_config_t};

pub mod log {
    use core::fmt;
    
    use sel4_logging::log::Record;
    use sel4_logging::{LevelFilter, Logger, LoggerBuilder};
    use sel4_microkit::debug_print;

    const LOG_LEVEL: LevelFilter = LevelFilter::Debug;

    pub static LOGGER: Logger = LoggerBuilder::const_default()
        .level_filter(LOG_LEVEL)
        .fmt(format)
        .write(|s| debug_print!("{}", s))
        .build();

    fn format(record: &Record, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "MMC DRIVER|{}: {}", record.level(), record.args())
    }
}

#[unsafe(no_mangle)]
#[unsafe(link_section = ".blk_driver_config")]
pub static mut BLK_DRIVER_CONFIG: blk_driver_config_t = unsafe { core::mem::zeroed() };

#[unsafe(no_mangle)]
#[unsafe(link_section = ".device_resources")]
pub static mut DEVICE_RESOURCES: device_resources_t = unsafe { core::mem::zeroed() };

#[unsafe(no_mangle)]
#[unsafe(link_section = ".timer_client_config")]
pub static mut TIMER_CLIENT_CONFIG: timer_client_config_t = unsafe { core::mem::zeroed() };
