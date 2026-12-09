//
// Copyright 2026, DornerWorks
//
// SPDX-License-Identifier: BSD-2-Clause
//

#![no_std]
#![no_main]

mod config;
mod timer;

use log::{debug, warn};
use blk_driver_core::{CardInfo, DmaRegion, Driver, DriverStatus, IoError, Op, Outcome, Request};
use sel4_microkit::{protection_domain, Channel, ChannelSet, Handler, Infallible};
use sel4_sddf_blkqueue::{BLK_TRANSFER_SIZE, BlkQueueHandle, BlkReq, BlkReqCode, BlkResp, BlkRespStatus, StorageInfo};

use crate::config::{BLK_DRIVER_CONFIG, DEVICE_RESOURCES, TIMER_CLIENT_CONFIG};
use crate::timer::SddfTimer;

const SECTOR_SIZE: u64 = blk_driver_core::SECTOR_SIZE as u64;
const SECTORS_PER_BLOCK: u64 = BLK_TRANSFER_SIZE as u64 / SECTOR_SIZE;

#[protection_domain]
fn init() -> HandlerImpl {
    config::log::LOGGER.set().unwrap();

    debug!("Running eMMC driver!");

    let mut blk_config = unsafe { BLK_DRIVER_CONFIG };
    let mut device_resources = unsafe { DEVICE_RESOURCES };
    let mut timer_config = unsafe { TIMER_CLIENT_CONFIG };

    assert!(
        unsafe { sddf_sys::blk_config_check_magic((&raw mut blk_config).cast()) },
        "blk driver config has bad magic"
    );
    assert!(
        unsafe { sddf_sys::device_resources_check_magic(&raw mut device_resources) },
        "device resources have bad magic"
    );
    assert!(
        device_resources.num_regions >= 1 && device_resources.num_irqs >= 1,
        "expected at least the SDHCI register region and IRQ"
    );

    let queue = BlkQueueHandle::from_vaddrs(
        blk_config.virt.req_queue.vaddr.cast(),
        blk_config.virt.resp_queue.vaddr.cast(),
        blk_config.virt.num_buffers.into(),
    );

    let storage_info = unsafe {
        StorageInfo::from_vaddr(blk_config.virt.storage_info.vaddr.cast())
    };

    let adma_table = if device_resources.num_regions >= 2 {
        let table = device_resources.regions[1];
        Some(DmaRegion {
            vaddr: table.region.vaddr.cast(),
            phys_addr: table.io_addr as u64,
            size: table.region.size as usize,
        })
    } else {
        None
    };

    let timer = if unsafe { sddf_sys::timer_config_check_magic((&raw mut timer_config).cast()) } {
        Some(SddfTimer::new(Channel::new(timer_config.driver_id.into())))
    } else {
        warn!("Using driver without a timer");
        None
    };

    let timer_channel = match &timer {
        Some(timer) => Some(timer.channel()),
        None => None,
    };

    let driver = unsafe {
        Driver::new(device_resources.regions[0].region.vaddr.cast(), adma_table, timer)
    }.ok();

    let mut handler = HandlerImpl {
        queue,
        storage_info,
        num_buffers: blk_config.virt.num_buffers,
        virt_channel: Channel::new(blk_config.virt.id.into()),
        irq_channel: Channel::new(device_resources.irqs[0].id.into()),
        timer_channel,
        driver,
        inflight: None,
    };

    if let Some(driver) = handler.driver.as_ref() {
        debug!("DMA Mode: {:?}", driver.dma_mode());
    }

    if handler.driver.is_none() {
        handler.publish_storage_info(None);
    }
    handler
}

struct HandlerImpl {
    queue: BlkQueueHandle<'static>,
    storage_info: StorageInfo<'static>,
    num_buffers: u16,
    virt_channel: Channel,
    irq_channel: Channel,
    timer_channel: Option<Channel>,
    driver: Option<Driver<SddfTimer>>,
    inflight: Option<u32>,
}

impl HandlerImpl {    
    fn driver_status(&self) -> DriverStatus {
        self.driver.as_ref().map_or(DriverStatus::Inactive, Driver::status)
    }

    fn publish_storage_info(&mut self, card: Option<CardInfo>) {
        let info = &mut self.storage_info;
        info.set_read_only(card.is_none());
        info.set_sector_size(SECTOR_SIZE as u16);
        info.set_block_size(1);
        info.set_queue_depth(self.num_buffers);
        info.set_capacity(card.map_or(0, |card| card.capacity / BLK_TRANSFER_SIZE as u64));
        info.set_ready(true);
    }

    fn on_outcome(&mut self, outcome: Outcome) {
        match outcome {
            Outcome::Ready(card) => {
                self.publish_storage_info(Some(card))
            },
            Outcome::InitFailed(_) => {
                self.driver = None;
                self.publish_storage_info(None);
            },
            Outcome::Completed { result, sectors_done } => {
                let id = self.inflight.take().expect("completion without a request inflight");
                let status = match result {
                    Ok(()) => BlkRespStatus::Ok,
                    Err(err) => Self::resp_status(err),
                };
                let blocks = (u64::from(sectors_done) / SECTORS_PER_BLOCK) as u16;
                self.respond(BlkResp::new(status, blocks, id));
                self.virt_channel.notify();
            },
        }
    }

    fn respond(&mut self, resp: BlkResp) {
        self.queue.enqueue_resp(resp).expect("response queue full after checking it had room");
    }

    fn handle_requests(&mut self) {
        let mut responded = false;

        while self.inflight.is_none() && !self.queue.resp_is_full() {
            let status = self.driver_status();
            if let DriverStatus::Bringup = status {
                break;
            }
            let Some(req) = self.queue.dequeue_req() else {
                break;
            };

            let blk_status = match (status, req.code()) {
                (_, Err(_)) => {
                    BlkRespStatus::ErrInvalidParam
                },
                (DriverStatus::Inactive, _) => {
                    BlkRespStatus::ErrNoDevice
                },
                (_, Ok(BlkReqCode::Flush | BlkReqCode::Barrier)) => {
                    BlkRespStatus::Ok
                },
                (_, Ok(BlkReqCode::Read)) => {
                    match self.submit_request(Op::Read, &req) {
                        Ok(()) => continue,
                        Err(err) => Self::resp_status(err),
                    }
                },
                (_, Ok(BlkReqCode::Write)) => {
                    match self.submit_request(Op::Write, &req) {
                        Ok(()) => continue,
                        Err(err) => Self::resp_status(err),
                    }
                },
            };
            self.respond(BlkResp::new(blk_status, 0, req.id()));
            responded = true;
        }

        if responded {
            self.virt_channel.notify();
        }
    }

    fn submit_request(&mut self, op: Op, req: &BlkReq) -> Result<(), IoError> {
        let driver = self.driver.as_mut().ok_or(IoError::Busy)?;
        let sector = req
            .block_number()
            .checked_mul(SECTORS_PER_BLOCK)
            .ok_or(IoError::InvalidRequest)?;
        let sectors = u32::from(req.count()) * SECTORS_PER_BLOCK as u32;

        driver.submit_request(
            Request {
                op,
                phys_addr: req.io_or_offset(),
                sector,
                sectors,
            })?;
        self.inflight = Some(req.id());

        Ok(())
    }

    fn resp_status(err: IoError) -> BlkRespStatus {
        match err {
            IoError::InvalidRequest => BlkRespStatus::ErrInvalidParam,
            IoError::Busy => BlkRespStatus::ErrUnspec,
            IoError::Controller(_) | IoError::Transfer(_) | IoError::CardStatus(_) => BlkRespStatus::ErrIo,
        }
    }
}

impl Handler for HandlerImpl {
    type Error = Infallible;

    fn notified(&mut self, channels: ChannelSet) -> Result<(), Self::Error> {
        if channels.contains(self.irq_channel) {
            if let Some(driver) = self.driver.as_mut() {
                let outcome = driver.handle_interrupt();
                if let Some(outcome) = outcome {
                    self.on_outcome(outcome);
                }
                self.irq_channel.irq_ack().unwrap();
            }
        }

        if let Some(timer_channel) = self.timer_channel {
            if channels.contains(timer_channel) {
                if let Some(driver) = self.driver.as_mut() {
                    let outcome = driver.handle_timeout();
                    if let Some(outcome) = outcome {
                        self.on_outcome(outcome);
                    }
                }
            }
        }

        self.handle_requests();

        Ok(())
    }
}
