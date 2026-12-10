//
// Copyright 2026, DornerWorks
//
// SPDX-License-Identifier: BSD-2-Clause
//

use core::time::Duration;

use blk_driver_core::Timer;
use sel4_microkit::{Channel, MessageInfo, get_mr, set_mr};
use sddf_sys::{SDDF_TIMER_GET_TIME, SDDF_TIMER_SET_TIMEOUT};

pub struct SddfTimer {
    channel: Channel,
}

impl SddfTimer {
    pub fn new(channel: Channel) -> Self {
        Self {
            channel
        }
    }

    pub fn channel(&self) -> Channel {
        self.channel
    }
}

impl Timer for SddfTimer {
    fn now(&self) -> Duration {
        self.channel.pp_call(MessageInfo::new(SDDF_TIMER_GET_TIME.into(), 0));
        Duration::from_nanos(get_mr(0))
    }

    fn set_timeout(&mut self, duration: Duration) {
        set_mr(0, u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX));
        self.channel.pp_call(MessageInfo::new(SDDF_TIMER_SET_TIMEOUT.into(), 1));
    }
}
