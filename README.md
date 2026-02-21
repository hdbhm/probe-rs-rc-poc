# Probe-RS v0.31 System Bus Bug Example

This is a small POC that should trigger a race condition in probe-rs' handling
of system bus accesses on RISC-V platforms, causing probe-rs to read arbitrary
data, which can have different effects. Most visibly, this example should cause
`probe-rs` to output `WARN probe_rs::util::rtt::client: RTT read pointer changed, re-attaching`,
but, on a more complex research prototype, I have also observed other erroneous
behavior, like re-printing of old messages or a corrupted defmt stream for
example.

## Setup

I tested the example on an
[ESP32-C3-WROOM-02](https://documentation.espressif.com/esp32-c3-wroom-02_datasheet_en.pdf)
based custom PCB that is connected to the host via its internal USB JTAG and has
a CAN transceiver connected to GPIO pins 2 (tx) and 3 (rx). If you do not have a
transceiver, it should still work if you connect GPIO pins 2 and 3 directly and
replace `TwaiConfiguration::new()` in line 78 of `main.rs` with
`TwaiConfiguration::new_no_transceiver()`.  The example also uses the SPI
controller, but it should not be necessary to connect a device to the configured SPI
Pins.

## Running

From my experience, it is best to pipe the device's defmt RTT output to a file.
This way the warning will be visible on the commandline:

```sh
cargo run --release >output.log
```

It might take some time until the race condition is triggered, but it should
occur within a few minutes. Unfortunately, when adding debug output to probe-rs
(e.g. `RUST_LOG="info,probe_rs::architecture::riscv::communication_interface"`)
the timing is slightly off, which means I have not observed the warning in that
case. However, the debug output of the `sbcs` register (`Read DM register 'sbcs'`)
shows `sbbusyerror: true` after some time, indicating that stale data might have been
read by the host.
