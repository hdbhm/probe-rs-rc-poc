#![no_std]
#![no_main]

use defmt_rtt as _;
use ed25519_dalek::{Signer as _, SigningKey};
use embassy_sync::{
    blocking_mutex::raw::CriticalSectionRawMutex,
    channel::{Channel, Receiver, Sender},
};
use embedded_can::Frame as _;
use esp_backtrace as _;
use esp_hal::{
    Async, Blocking,
    dma::{DmaRxBuf, DmaTxBuf},
    dma_buffers,
    interrupt::{self, Priority},
    peripherals::Interrupt,
    rng::{Trng, TrngSource},
    spi::{
        self,
        master::{Spi, SpiDmaBus},
    },
    system::Cpu,
    time::Rate,
    twai::{EspTwaiFrame, StandardId, TwaiConfiguration},
};
use esp_rtos::embassy::InterruptExecutor;
use sha2::{Digest, Sha256};
use static_cell::StaticCell;

esp_bootloader_esp_idf::esp_app_desc!();

const MESSAGE_SIZE: usize = 96;

#[derive(Debug, Clone, Copy)]
pub struct Message([u8; MESSAGE_SIZE]);

impl Message {
    pub fn new() -> Self {
        Self([0u8; MESSAGE_SIZE])
    }
}

type CrossPrioChannel = Channel<CriticalSectionRawMutex, Message, 4>;
type CrossPrioReceiver = Receiver<'static, CriticalSectionRawMutex, Message, 4>;
type CrossPrioSender = Sender<'static, CriticalSectionRawMutex, Message, 4>;

#[esp_rtos::main]
async fn main(spawner: embassy_executor::Spawner) {
    let config = esp_hal::Config::default().with_cpu_clock(esp_hal::clock::CpuClock::max());
    let peripherals = esp_hal::init(config);

    // Force on the CPU clock gate during wfi so that the debug module can always read memory.
    peripherals
        .SYSTEM
        .register_block()
        .cpu_per_conf()
        .write(|w| w.cpu_wait_mode_force_on().set_bit());

    let timg0 = esp_hal::timer::timg::TimerGroup::new(peripherals.TIMG0);
    let sw_int =
        esp_hal::interrupt::software::SoftwareInterruptControl::new(peripherals.SW_INTERRUPT);
    esp_rtos::start(timg0.timer0, sw_int.software_interrupt0);

    static HIGH_PRIO_EXECUTOR: StaticCell<InterruptExecutor<2>> = StaticCell::new();
    let high_prio_executor =
        HIGH_PRIO_EXECUTOR.init(InterruptExecutor::new(sw_int.software_interrupt2));
    let high_prio_spawner = high_prio_executor.start(Priority::Priority3);
    defmt::info!("runtime system initialization successful");

    defmt::info!("setting up twai task");
    static TWAI_CHANNEL: StaticCell<CrossPrioChannel> = StaticCell::new();
    let twai_channel = TWAI_CHANNEL.init(CrossPrioChannel::new());
    static SPI_CHANNEL: StaticCell<CrossPrioChannel> = StaticCell::new();
    let spi_channel = SPI_CHANNEL.init(CrossPrioChannel::new());

    let twai_config = TwaiConfiguration::new(
        peripherals.TWAI0,
        peripherals.GPIO3,
        peripherals.GPIO2,
        esp_hal::twai::BaudRate::B1000K,
        esp_hal::twai::TwaiMode::SelfTest,
    );
    high_prio_spawner.must_spawn(twai_task(
        twai_config,
        twai_channel.receiver(),
        spi_channel.sender(),
    ));

    defmt::info!("setting up spi task");
    let (rx_buf, rx_descriptors, tx_buf, tx_descriptors) = dma_buffers!(1024, 1024);
    let dma_rx_buf = DmaRxBuf::new(rx_descriptors, rx_buf).unwrap();
    let dma_tx_buf = DmaTxBuf::new(tx_descriptors, tx_buf).unwrap();
    let spi_config = spi::master::Config::default()
        .with_frequency(Rate::from_mhz(20))
        .with_mode(spi::Mode::_0);
    let spi = Spi::new(peripherals.SPI2, spi_config)
        .unwrap()
        .with_miso(peripherals.GPIO5)
        .with_mosi(peripherals.GPIO6)
        .with_sck(peripherals.GPIO7)
        .with_dma(peripherals.DMA_CH0)
        .with_buffers(dma_rx_buf, dma_tx_buf)
        .into_async();
    spawner.must_spawn(spi_task(spi, spi_channel.receiver()));

    let _trng_source = TrngSource::new(peripherals.RNG, peripherals.ADC1);
    let mut rng = Trng::try_new().unwrap();
    let mut buf = [0; 512];
    let pk = SigningKey::generate(&mut rng);
    let mut hash = Sha256::new();
    let mut i = 0;
    loop {
        defmt::info!("New message {}", i);
        let mut msg = Message::new();
        defmt::info!("Reading in data {}", i);
        rng.read(&mut buf);
        defmt::info!("Generating Digest {}", i);
        hash.update(buf);
        let digest = hash.finalize_reset();
        msg.0[0..32].copy_from_slice(&digest);
        defmt::info!("Signing {}", i);
        let signature = pk.sign(&digest);
        msg.0[32..MESSAGE_SIZE].copy_from_slice(&signature.to_bytes());
        twai_channel.send(msg).await;
        i += 1;
    }
}

#[embassy_executor::task]
async fn twai_task(
    twai_config: TwaiConfiguration<'static, Blocking>,
    twai_rx: CrossPrioReceiver,
    twai_tx: CrossPrioSender,
) {
    let mut twai = twai_config.into_async().start();
    // Make sure Interrupt handler runs at a higher priority than the task itself.
    interrupt::disable(Cpu::current(), Interrupt::TWAI0);
    interrupt::enable(Interrupt::TWAI0, interrupt::Priority::Priority4).unwrap();

    let mut i = 0u64;
    loop {
        let message = twai_rx.receive().await;
        let mut buf = &message.0[..];

        defmt::info!("Sending twai message for i = {}", i);
        while !buf.is_empty() {
            let (chunk, remaining) = buf.split_at(8);
            let f = EspTwaiFrame::new_self_reception(StandardId::new(0).unwrap(), chunk).unwrap();
            twai.transmit_async(&f).await.unwrap();
            buf = remaining;
        }

        defmt::info!("Receiving twai message for i = {}", i);
        let mut recv_buf = [0u8; MESSAGE_SIZE];
        let mut total = 0;
        while total != MESSAGE_SIZE {
            let f = twai.receive_async().await.unwrap();
            let len = f.dlc();
            recv_buf[total..(total + len)].copy_from_slice(f.data());
            total += len;
        }
        defmt::info!("Received twai message for i = {}", i);

        twai_tx.send(message).await;
        i += 1;
    }
}

#[embassy_executor::task]
async fn spi_task(mut spi: SpiDmaBus<'static, Async>, rx: CrossPrioReceiver) {
    let mut i = 0u64;
    loop {
        let msg = rx.receive().await;
        defmt::info!("Sending block {} to SPI", i);
        spi.write_async(&msg.0).await.unwrap();
        defmt::info!("Sent message {} to SPI", i);
        i += 1;
    }
}
