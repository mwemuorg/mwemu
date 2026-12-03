# Using MWEMU programatically

just modify the main and implement your custom emulation.

# normal usage

The main instatiates emu module, set the config, loads the binary and run.


```rust
    let mut emu = Emu::new(Arch::X86);
    
    emu.set_config(cfg);
    emu.init();
    emu.load_code(&filename.to_string());

    emu.run(0);
```

in run method we can specify a stop address, when emulator reach this address will end the run function.
So we can do multiple runs.

but run(0) means forever.

# calling a specific function

```rust

    let mut emu = Emu::new(Arch::X86);
    
    emu.set_config(cfg);
    emu.init();
    emu.load_code(&filename.to_string());
    emu.disable_ctrlc();
    
    // alloc a buffer needed to generate the key
    let buff = emu.alloc("key_buffer", 1024);

    // set eip
    emu.regs.set_eip(my_crypto_function_address);  // or emu.regs.rip = my_function_address   in 64bits

    // params pushed in reverse order
    emu.stack_push32(length);
    emu.stack_push32(buff);
    emu.stack_push32(seed);
    emu.stack_push32(0); // return address 

    emu.run(ret_address); // stop on latest ret, dont emulate it that will jump to zero.

    // show the buffer in the screen
    emu.maps.dump(buff);

    // you can spawn the console if needed
    emu.spawn_console();
```

you can build a program that decrypt stuff by emulating malwares's decryption functions.

## Observing memory writes

Call `emu.maps.observe_writes()` after loading the guest to observe subsequent writes. Each cursor reads the same history independently. Reading it leaves the instruction cache and file synchronization state intact.

```rust
let mut cursor = emu.maps.observe_writes();
// Run a step or another bounded interval here.
let batch = cursor.read();
if batch.missed != 0 {
    println!("missed {} writes", batch.missed);
}
for write in batch.writes {
    println!("{}: {:?} + {} bytes, changed={}", write.generation, write.backing, write.len, write.changed);
}
```

Each event describes the committed byte range in its backing store. Writes through two views of the same bytes have the same backing ID and offset. A mapped write records the guest address even when an API handler issued it. A same-value store has `changed == false`. Linux file synchronization reports the spans whose bytes changed. A denied or empty write produces no event. A successful write across two maps produces an event for each backing span.

To correlate a write with execution through another view, resolve the instruction address with `cursor.location(&emu.maps, pc)` in an instruction hook and call `write.overlaps(location, instruction_len)`. Split an instruction that spans two maps at the boundary. Events contain metadata. To capture the bytes at a particular step, read them before resuming the guest.

The history retains the latest `MemoryWriteCursor::CAPACITY` events. A reader that falls behind receives the retained events and an exact count in `missed`. The last cursor's drop releases the history. Observers follow guest process switches and successful Linux `exec` calls. Host clones and restored snapshots start without observers. Map creation, host backing replacement and unmapping are lifecycle operations and do not generate write events.

