//
// Copyright 2026, DornerWorks
//
// SPDX-License-Identifier: BSD-2-Clause
//

#![no_std]

use core::task::{Poll, ready};
use core::time::Duration;

use sdmmc::{CardStatus, Command, Csd, IfCond, Ocr, PublishedRca};
pub use sdmmc::SECTOR_SIZE;
pub use zynqmp_hal::sdhci::DmaMode;
use zynqmp_hal::sdhci::adma::DescriptorTable;
use zynqmp_hal::sdhci::{DataTransfer, Device, HostError, ErrorFlags, Events, Ready, Reset};

/// [SD-PHY] 4.2, Card Identification Mode, and 4.2.1, Card Reset
pub const IDENTIFICATION_CLOCK_HZ: u32 = 400_000;
/// [SD-PHY] 2, System Features, and 4.3, Data Transfer Mode
pub const DEFAULT_SPEED_CLOCK_HZ: u32 = 25_000_000;

/// [SD-PHY] 6.4.1.1, Power Up Time of Card
const POWER_UP_DELAY: Duration = Duration::from_millis(2);
/// [SD-PHY] 4.2.3, Card Initialization and Identification Process
const OP_COND_TIMEOUT: Duration = Duration::from_secs(1);
const OP_COND_RETRY_DELAY: Duration = Duration::from_millis(10);
/// Estimated, not measured. Fall back on this if no timer is provided.
const POWER_UP_CMD0_COUNT: u32 = 10;
/// [SD-PHY] 4.2.3, Card Initialization and Identification Process
/// Estimated, not measured. Fall back on this if no timer is provided.
const MAX_OP_COND_ATTEMPTS: u32 = 4000;
/// [SD-PHY] 4.3.13, Table 4-18
const IF_COND_CHECK_PATTERN: u8 = 0xAA;

#[derive(Debug, Copy, Clone, Default, PartialEq, Eq)]
pub struct CardInfo {
    pub rca: u16,
    pub high_capacity: bool,
    pub capacity: u64,
}

impl CardInfo {
    pub fn sectors(&self) -> u64 {
        self.capacity / u64::from(SECTOR_SIZE)
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum InitError {
    Controller(HostError),
    Command {
        index: u8,
        error: ErrorFlags
    },
    NoIfCondResponse,
    IfCondRejected(u32),
    UnsupportedVoltage(u32),
    NotAppCmd,
    OpCondTimeout,
    UnsupportedCSD(u8),
}

impl From<HostError> for InitError {
    fn from(err: HostError) -> Self {
        InitError::Controller(err)
    }
}

impl From<CommandError> for InitError {
    fn from(err: CommandError) -> Self {
        match err {
            CommandError::Controller(err) => InitError::Controller(err),
            CommandError::Failed { index, error } => InitError::Command { index, error },
            CommandError::NotAppCmd => InitError::NotAppCmd,
        }
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum IoError {
    InvalidRequest,
    Busy,
    Controller(HostError),
    Transfer(ErrorFlags),
    CardStatus(u32),
}

impl From<HostError> for IoError {
    fn from(err: HostError) -> Self {
        IoError::Controller(err)
    }
}

impl From<CommandError> for IoError {
    fn from(err: CommandError) -> Self {
        match err {
            CommandError::Controller(err) => IoError::Controller(err),
            CommandError::Failed { error, .. } => IoError::Transfer(error),
            CommandError::NotAppCmd => IoError::InvalidRequest,
        }
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
enum CommandError {
    Controller(HostError),
    Failed {
        index: u8,
        error: ErrorFlags
    },
    NotAppCmd,
}

impl From<HostError> for CommandError {
    fn from(err: HostError) -> Self {
        CommandError::Controller(err)
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct DmaRegion {
    pub vaddr: *mut (),
    pub phys_addr: u64,
    pub size: usize,
}

pub trait Timer {
    fn now(&self) -> Duration;
    fn set_timeout(&mut self, duration: Duration);
}

pub enum NoTimer {}

impl Timer for NoTimer {
    fn now(&self) -> Duration {
        match *self{}
    }

    fn set_timeout(&mut self, _duration: Duration) {
        match *self {}
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Op {
    Read,
    Write,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct Request {
    pub op: Op,
    pub phys_addr: u64,
    pub sector: u64,
    pub sectors: u32,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Outcome {
    Ready(CardInfo),
    InitFailed(InitError),
    Completed {
        result: Result<(), IoError>,
        sectors_done: u32,
    },
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum DriverStatus {
    Inactive,
    Bringup,
    Active,
}

#[derive(Debug, Copy, Clone, Default, PartialEq, Eq)]
enum CommandState {
    #[default]
    Init,
    Send,
    Recv,
    Done,
}

#[derive(Debug, Copy, Clone, Default, PartialEq, Eq)]
struct CommandStates {
    normal: CommandState,
    app_prefix: CommandState,
}

#[derive(Debug, Copy, Clone, Default, PartialEq, Eq)]
enum InitState {
    #[default]
    Reset,
    PowerUp,
    CardIdent,
    BusWidth,
    BlockLength,
    Done,
}

#[derive(Debug, Copy, Clone, Default, PartialEq, Eq)]
enum CardIdentState {
    #[default]
    Init,
    IfCond,
    OpCondInquiry,
    OpCond,
    SendCID,
    SendRCA,
    FrequencyChange,
    SendCSD,
    CardSelect,
    Done,
}

#[derive(Debug, Copy, Clone, Default, PartialEq, Eq)]
enum DataState {
    #[default]
    Init,
    Send,
    Stop {
        error: IoError,
    },
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
struct Transfer {
    req: Request,
    done: u32,
    chunk: u32,
}

#[derive(Debug, Copy, Clone, Default, PartialEq, Eq)]
struct DriverState {
    command: CommandStates,
    init: InitState,
    card_ident: CardIdentState,
    wait_until: Option<Duration>,
    go_idle_count: u32,
    op_cond_start: Option<Duration>,
    op_cond_attempts: u32,
    op_cond_retry: bool,
    data_transfer: DataState,
    request: Option<Transfer>,
}

pub struct Driver<T: Timer> {
    dev: Device<Ready>,
    base_clock_hz: u32,
    max_chunk_sectors: u32,
    sdma_next: u32,
    events: Events,
    status: DriverStatus,
    state: DriverState,
    card_info: CardInfo,
    timer: Option<T>,
}

impl<T: Timer> Driver<T> {
    pub unsafe fn new(regs: *mut (), adma_table: Option<DmaRegion>, timer: Option<T>) -> Result<Self, InitError> {
        let adma_table = match adma_table {
            Some(region) => {
                let adma_table = unsafe { DescriptorTable::new(region.vaddr, region.phys_addr, region.size) }
                    .map_err(HostError::Adma)?;
                Some(adma_table)
            },
            None => {
                None
            },
        };

        let dev: Device<Reset> = unsafe { Device::new(regs.cast()) };
        let dev = dev.init(adma_table)?;
        
        let mut driver = Self {
            base_clock_hz: dev.base_clock_hz(),
            max_chunk_sectors: u32::from(dev.max_blocks()) & !7,
            dev,
            sdma_next: 0,
            events: Events::default(),
            status: DriverStatus::Bringup,
            state: DriverState::default(),
            card_info: CardInfo::default(),
            timer,
        };

        if let Some(Outcome::InitFailed(err)) = driver.do_bringup() {
            return Err(err);
        }

        Ok(driver)
    }
    
    pub fn status(&self) -> DriverStatus {
        self.status
    }

    pub fn dma_mode(&self) -> DmaMode {
        self.dev.dma_mode()
    }

    pub fn submit_request(&mut self, req: Request) -> Result<(), IoError> {
        if self.status != DriverStatus::Active || self.state.request.is_some() {
            return Err(IoError::Busy);
        }
        self.validate_request(&req)?;
        self.state.request = Some(
            Transfer {
                req,
                done: 0,
                chunk: 0,
            }
        );

        if let Some(Outcome::Completed { result: Err(err), .. }) = self.handle_request() {
            return Err(err);
        }
        Ok(())
    }

    pub fn handle_timeout(&mut self) -> Option<Outcome> {
        self.resume()
    }

    /// [SD-HOST] 3.7.2.2, Using SDMA
    pub fn handle_interrupt(&mut self) -> Option<Outcome> {
        let events = self.dev.collect_events();

        if events.dma_boundary && !events.transfer_complete {
            self.dev.resume_sdma(self.sdma_next);
            self.sdma_next = self.dev.next_sdma_boundary(self.sdma_next);
        }

        self.events.command_complete |= events.command_complete;
        self.events.transfer_complete |= events.transfer_complete;
        self.events.error = self.events.error.or(events.error);

        self.resume()
    }

    fn resume(&mut self) -> Option<Outcome> {
        match self.status {
            DriverStatus::Bringup => self.do_bringup(),
            DriverStatus::Active => self.handle_request(),
            DriverStatus::Inactive => None,
        }
    }

    /// [SD-HOST] 2.2.1, SDMA System Address Register
    fn validate_request(&self, req: &Request) -> Result<(), IoError> {
        let bytes = u64::from(req.sectors) * u64::from(SECTOR_SIZE);
        let end = req.sector.checked_add(u64::from(req.sectors));
        let buffer_end = req.phys_addr.checked_add(bytes);
        let is_high_capacity = self.card_info.high_capacity;
        let valid = req.sectors > 0
            && end.is_some_and(|end| end <= self.card_info.sectors())
            && buffer_end.is_some_and(|end| end <= 1 << 32)
            && end.is_some_and(|end| Command::block_address(end - 1, is_high_capacity).is_some());

        if valid {
            Ok(())
        } else {
            Err(IoError::InvalidRequest)
        }
    }

    fn do_bringup(&mut self) -> Option<Outcome> {
        let Poll::Ready(result) = self.init() else {
            return None;
        };
        self.state.init = InitState::default();

        match result {
            Ok(()) => {
                self.status = DriverStatus::Active;
                Some(Outcome::Ready(self.card_info))
            },
            Err(err) => {
                self.status = DriverStatus::Inactive;
                self.card_info = CardInfo::default();
                Some(Outcome::InitFailed(err))
            },
        }
    }

    fn handle_request(&mut self) -> Option<Outcome> {
        let mut transfer = self.state.request?;
        let poll = self.transfer_blocks(&mut transfer);
        self.state.request = Some(transfer);

        let Poll::Ready(result) = poll else {
            return None;
        };
        self.state.data_transfer = DataState::default();
        self.state.request = None;

        Some(Outcome::Completed { result, sectors_done: transfer.done })
    }

    fn init(&mut self) -> Poll<Result<(), InitError>> {
        loop {
            match self.state.init {
                InitState::Reset => {
                    // The controller itself was reset by `Device::init`.
                    self.dev.power_on_3v3();
                    self.dev.set_clock(self.base_clock_hz, IDENTIFICATION_CLOCK_HZ)?;
                    self.dev.set_bus_width(1);
                    self.dev.enable_signals();

                    self.state.init = InitState::PowerUp;
                },
                InitState::PowerUp => {
                    ready!(self.wait(POWER_UP_DELAY));

                    self.state.init = InitState::CardIdent;
                },
                InitState::CardIdent => {
                    let result = ready!(self.perform_card_identification_and_select());
                    self.state.card_ident = CardIdentState::default();
                    result?;

                    self.state.init = InitState::BusWidth;
                },
                InitState::BusWidth => {
                    // [SD-HOST] 3.4, Changing Bus Width
                    let result = ready!(self.send_command(Command::ACMD6_SET_BUS_WIDTH { width: 4 }, None));
                    self.state.command = CommandStates::default();
                    result?;
                    self.dev.set_bus_width(4);

                    self.state.init = InitState::BlockLength;
                },
                InitState::BlockLength => {
                    // SDHC/SDXC fix the block length at 512 bytes; only SDSC needs CMD16 ([SD-PHY] 4.3.14).
                    if !self.card_info.high_capacity {
                        let result = ready!(self.send_command(Command::CMD16_SET_BLOCKLEN { len: SECTOR_SIZE }, None));
                        self.state.command = CommandStates::default();
                        result?;
                    }

                    self.state.init = InitState::Done;
                },
                InitState::Done => {
                    return Poll::Ready(Ok(()))
                },
            }
        }
    }

    /// [SD-HOST] 3.6, Card Initialization and Identification, and [SD-PHY] 4.2.3
    fn perform_card_identification_and_select(&mut self) -> Poll<Result<(), InitError>> {
        loop {
            match self.state.card_ident {
                CardIdentState::Init => {
                    let count = if self.timer.is_some() { 1 } else { POWER_UP_CMD0_COUNT };
                    loop {
                        let result = ready!(self.send_command(Command::CMD0_GO_IDLE_STATE, None));
                        self.state.command = CommandStates::default();
                        result?;

                        self.state.go_idle_count += 1;
                        if self.state.go_idle_count >= count {
                            break;
                        }
                    }

                    self.state.card_ident = CardIdentState::IfCond;
                },
                CardIdentState::IfCond => {
                    let result = ready!(self.send_command(Command::CMD8_SEND_IF_COND { check_pattern: IF_COND_CHECK_PATTERN }, None));
                    self.state.command = CommandStates::default();
                    match result {
                        Err(CommandError::Failed { error, .. }) if error.command_timeout() => {
                            return Poll::Ready(Err(InitError::NoIfCondResponse));
                        }
                        result => result?,
                    }

                    let r7 = IfCond::new(self.dev.response());
                    if !r7.accepted(IF_COND_CHECK_PATTERN) {
                        return Poll::Ready(Err(InitError::IfCondRejected(r7.value)));
                    }

                    self.state.card_ident = CardIdentState::OpCondInquiry;
                },
                CardIdentState::OpCondInquiry => {
                    let result = ready!(self.send_command(Command::ACMD41_SD_SEND_OP_COND_INQUIRY, None));
                    self.state.command = CommandStates::default();
                    result?;

                    let ocr = Ocr::new(self.dev.response());
                    if !ocr.supports_3v3() {
                        return Poll::Ready(Err(InitError::UnsupportedVoltage(ocr.reg.get())));
                    }

                    self.state.card_ident = CardIdentState::OpCond;
                },
                CardIdentState::OpCond => {
                    if let (Some(timer), None) = (&self.timer, self.state.op_cond_start) {
                        self.state.op_cond_start = Some(timer.now());
                    }

                    let ocr = loop {
                        if self.state.op_cond_retry {
                            ready!(self.wait(OP_COND_RETRY_DELAY));
                            self.state.op_cond_retry = false;
                        }
                        
                        let result = ready!(self.send_command(Command::ACMD41_SD_SEND_OP_COND, None));
                        self.state.command = CommandStates::default();
                        result?;

                        let ocr = Ocr::new(self.dev.response());
                        if ocr.is_powered_up() {
                            break ocr;
                        }

                        let timed_out = match (&self.timer, self.state.op_cond_start) {
                            (Some(timer), Some(start)) => {
                                timer.now().saturating_sub(start) > OP_COND_TIMEOUT
                            },
                            _ => {
                                self.state.op_cond_attempts += 1;
                                self.state.op_cond_attempts >= MAX_OP_COND_ATTEMPTS
                            },
                        };
                        if timed_out {
                            return Poll::Ready(Err(InitError::OpCondTimeout));
                        }
                        self.state.op_cond_retry = true;

                        self.state.op_cond_attempts += 1;
                        if self.state.op_cond_attempts >= MAX_OP_COND_ATTEMPTS {
                            return Poll::Ready(Err(InitError::OpCondTimeout));
                        }
                    };
                    self.state.op_cond_start = None;
                    self.card_info.high_capacity = ocr.is_high_capacity();

                    self.state.card_ident = CardIdentState::SendCID;
                },
                CardIdentState::SendCID => {
                    let result = ready!(self.send_command(Command::CMD2_ALL_SEND_CID, None));
                    self.state.command = CommandStates::default();
                    result?;

                    self.state.card_ident = CardIdentState::SendRCA;
                },
                CardIdentState::SendRCA => {
                    let result = ready!(self.send_command(Command::CMD3_SEND_RELATIVE_ADDR, None));
                    self.state.command = CommandStates::default();
                    result?;
                    self.card_info.rca = PublishedRca::new(self.dev.response()).rca();

                    self.state.card_ident = CardIdentState::FrequencyChange;
                },
                CardIdentState::FrequencyChange => {
                    // [SD-PHY] 4.3, Data Transfer Mode
                    self.dev.set_clock(self.base_clock_hz, DEFAULT_SPEED_CLOCK_HZ)?;

                    self.state.card_ident = CardIdentState::SendCSD;
                },
                CardIdentState::SendCSD => {
                    let result = ready!(self.send_command(Command::CMD9_SEND_CSD { rca: self.card_info.rca }, None));
                    self.state.command = CommandStates::default();
                    result?;

                    let csd = Csd::new(self.dev.response_long());
                    self.card_info.capacity =
                        csd.capacity().ok_or(InitError::UnsupportedCSD(csd.structure()))?;

                    self.state.card_ident = CardIdentState::CardSelect;
                },
                CardIdentState::CardSelect => {
                    let result = ready!(self.send_command(Command::CMD7_SELECT_DESELECT_CARD { rca: self.card_info.rca }, None));
                    self.state.command = CommandStates::default();
                    result?;

                    self.state.card_ident = CardIdentState::Done;
                },
                CardIdentState::Done => {
                    return Poll::Ready(Ok(()))
                },
            }
        }
    }

    fn wait(&mut self, delay: Duration) -> Poll<()> {
        let Some(timer) = self.timer.as_mut() else {
            return Poll::Ready(());
        };

        let now = timer.now();
        let deadline = *self.state.wait_until.get_or_insert(now + delay);
        if now >= deadline {
            self.state.wait_until = None;
            return Poll::Ready(());
        }

        timer.set_timeout(deadline - now);
        Poll::Pending
    }

    fn transfer_blocks(&mut self, transfer: &mut Transfer) -> Poll<Result<(), IoError>> {
        loop {
            match self.state.data_transfer {
                DataState::Init => {
                    transfer.chunk = (transfer.req.sectors - transfer.done).min(self.max_chunk_sectors);

                    self.state.data_transfer = DataState::Send;
                },
                DataState::Send => {
                    let (cmd, data) = self.data_command(transfer)?;
                    let result = ready!(self.send_command(cmd, Some(data)));
                    self.state.command = CommandStates::default();

                    let error = match result {
                        Err(err) => Some(IoError::from(err)),
                        Ok(()) => {
                            let status = CardStatus::new(self.dev.response());
                            (status.errors() != 0).then_some(IoError::CardStatus(status.value))
                        }
                    };
                    if let Some(error) = error {
                        // The card may still be sending or receiving: stop it.
                        self.state.data_transfer = DataState::Stop { error };
                        continue;
                    }

                    transfer.done += transfer.chunk;
                    if transfer.done == transfer.req.sectors {
                        return Poll::Ready(Ok(()));
                    }

                    self.state.data_transfer = DataState::Init;
                },
                DataState::Stop { error } => {
                    // [SD-HOST] 3.10.1, Error Interrupt Recovery. Whatever CMD12 returns, the request has failed.
                    let _ = ready!(self.send_command(Command::CMD12_STOP_TRANSMISSION, None));
                    self.state.command = CommandStates::default();

                    return Poll::Ready(Err(error));
                },
            }
        }
    }

    fn data_command(&self, transfer: &Transfer) -> Result<(Command, DataTransfer), IoError> {
        let req = transfer.req;
        let sector = req.sector + u64::from(transfer.done);
        let address = Command::block_address(sector, self.card_info.high_capacity).ok_or(IoError::InvalidRequest)?;
        let phys_addr = req.phys_addr + u64::from(transfer.done) * u64::from(SECTOR_SIZE);
        let phys_addr = u32::try_from(phys_addr).map_err(|_| IoError::InvalidRequest)?;

        let cmd = match (req.op, transfer.chunk > 1) {
            (Op::Read, false) => Command::CMD17_READ_SINGLE_BLOCK { address },
            (Op::Read, true) => Command::CMD18_READ_MULTIPLE_BLOCK { address },
            (Op::Write, false) => Command::CMD24_WRITE_BLOCK { address },
            (Op::Write, true) => Command::CMD25_WRITE_MULTIPLE_BLOCK { address },
        };

        Ok((cmd, DataTransfer { phys_addr, blocks: transfer.chunk as u16 }))
    }

    fn send_command(&mut self, cmd: Command, data: Option<DataTransfer>) -> Poll<Result<(), CommandError>> {
        if cmd.is_app() && self.state.command.app_prefix != CommandState::Done {
            let mut state = self.state.command.app_prefix;
            let poll = self.send_command_inner(&mut state, Command::CMD55_APP_CMD { rca: self.card_info.rca }, None);
            self.state.command.app_prefix = state;
            ready!(poll)?;

            if !CardStatus::new(self.dev.response()).app_cmd() {
                return Poll::Ready(Err(CommandError::NotAppCmd));
            }
        }

        let mut state = self.state.command.normal;
        let poll = self.send_command_inner(&mut state, cmd, data);
        self.state.command.normal = state;

        poll
    }

    fn send_command_inner(&mut self, state: &mut CommandState, cmd: Command, data: Option<DataTransfer>) -> Poll<Result<(), CommandError>> {
        loop {
            match *state {
                CommandState::Init => {
                    // `Device::send_command` waits for the inhibit bits itself.
                    *state = CommandState::Send;
                },
                CommandState::Send => {
                    self.events = Events::default();
                    self.dev.send_command(cmd, data)?;
                    if let Some(transfer) = data {
                        self.sdma_next = self.dev.next_sdma_boundary(transfer.phys_addr);
                    }

                    *state = CommandState::Recv;
                    return Poll::Pending;
                },
                CommandState::Recv => {
                    ready!(self.handle_interrupt_status(cmd))?;

                    *state = CommandState::Done;
                },
                CommandState::Done => {
                    return Poll::Ready(Ok(()))
                },
            }
        }
    }

    /// [SD-HOST] 3.7.1.2, The Sequence to Finalize a Command
    fn handle_interrupt_status(&mut self, cmd: Command) -> Poll<Result<(), CommandError>> {
        let events = self.events;

        if let Some(error) = events.error {
            self.events = Events::default();
            self.dev.reset_lines()?;
            return Poll::Ready(Err(CommandError::Failed { index: cmd.index(), error }));
        }

        // Data and R1b commands also end with Transfer Complete.
        if !events.command_complete || (cmd.uses_dat_line() && !events.transfer_complete) {
            return Poll::Pending;
        }

        self.events = Events::default();
        Poll::Ready(Ok(()))
    }
}
