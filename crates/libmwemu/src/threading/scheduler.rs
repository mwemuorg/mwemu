use crate::emu::Emu;
use crate::serialization::Serialization;
use crate::threading::context::ArchThreadState;
use crate::winapi::common::wait;
use std::io::Write;

/// Thread scheduling and management functions for the emulator
pub struct ThreadScheduler;

impl ThreadScheduler {
    /// Schedule and switch to the next runnable thread (round-robin)
    /// Always tries to switch to give each thread equal time
    /// Returns true if a thread switch occurred, false otherwise
    pub fn schedule_next_thread(emu: &mut Emu) -> bool {
        if emu.threads.is_empty() {
            return false;
        }

        'schedule: loop {
            if emu.os.is_windows() {
                wait::poll(emu);
            }
            let current = emu.current_thread_id;
            let count = emu.threads.len();
            // The current thread keeps the CPU only if no peer can run.
            for offset in 1..=count {
                let index = (current + offset) % count;
                if Self::is_thread_runnable(emu, index) {
                    Self::switch_to_thread(emu, index);
                    if emu.os.is_windows() {
                        if emu.current_thread().windows.pending_wait.is_some() {
                            wait::resume_dialog(emu);
                            if emu.execution_stopped() || emu.process_terminated {
                                return false;
                            }
                            if !emu.current_thread().is_runnable(emu.tick) {
                                continue 'schedule;
                            }
                        }
                        wait::deliver_apcs(emu);
                    }
                    return index != current;
                }
            }

            // More than one timer may expire before a wait-all becomes ready.
            if !Self::advance_to_next_wake(emu) {
                Self::log_thread_states(emu);
                log::error!("all threads blocked or suspended");
                return false;
            }
        }
    }

    /// Check if a specific thread is runnable
    fn is_thread_runnable(emu: &Emu, thread_idx: usize) -> bool {
        if thread_idx >= emu.threads.len() {
            return false;
        }

        emu.threads[thread_idx].is_runnable(emu.tick)
    }

    /// Advance emulator tick to the next thread wake time
    /// Returns true if time was advanced, false if no threads are waiting
    fn advance_to_next_wake(emu: &mut Emu) -> bool {
        let current_tick = emu.tick;
        let next_wake = emu
            .threads
            .iter()
            .filter(|thread| {
                thread.wake_tick > current_tick && thread.is_runnable(thread.wake_tick)
            })
            .map(|thread| thread.wake_tick)
            .chain(if emu.os.is_windows() {
                wait::next_deadline(emu)
            } else {
                None
            })
            .min();

        if let Some(next_wake) = next_wake {
            log::trace!(
                "⏰ Advancing tick from {} to {} (all threads sleeping)",
                current_tick,
                next_wake
            );
            emu.advance_to_guest_tick(next_wake);
            return true;
        }

        false
    }

    /// Log the current state of all threads for debugging
    pub fn log_thread_states(emu: &Emu) {
        log::trace!("=== Thread States ===");
        for (i, thread) in emu.threads.iter().enumerate() {
            let status = Self::get_thread_status_string(emu, i);
            let marker = if i == emu.current_thread_id {
                ">>>"
            } else {
                "   "
            };

            let thread_pc = match &thread.arch {
                ArchThreadState::X86 { regs, .. } => regs.rip,
                ArchThreadState::AArch64 { regs, .. } => regs.pc,
            };
            log::trace!(
                "{} Thread[{}]: ID=0x{:x}, PC=0x{:x}, Status={}",
                marker,
                i,
                thread.id,
                thread_pc,
                status
            );
        }
        log::trace!("Current tick: {}", emu.tick);
    }

    /// Get a human-readable status string for a thread
    pub(crate) fn get_thread_status_string(emu: &Emu, thread_idx: usize) -> String {
        let thread = &emu.threads[thread_idx];

        if thread.exit_value.is_some() {
            "EXITED".to_string()
        } else if thread.suspended {
            "SUSPENDED".to_string()
        } else if thread.wake_tick > emu.tick {
            format!("SLEEPING(wake={})", thread.wake_tick)
        } else if thread.windows.pending_wait.is_some() {
            "WAITING_WINDOWS".to_string()
        } else if thread.blocked_on_cs.is_some() {
            "BLOCKED_CS".to_string()
        } else if thread.joining.is_some() {
            "JOINING".to_string()
        } else if thread.blocked_on_lock.is_some() {
            "BLOCKED_LOCK".to_string()
        } else if thread.cond_wait.is_some() {
            "WAITING_COND".to_string()
        } else {
            "RUNNABLE".to_string()
        }
    }

    /// Switch execution context to a different thread
    pub fn switch_to_thread(emu: &mut Emu, thread_id: usize) -> bool {
        if thread_id >= emu.threads.len() {
            log::error!("Invalid thread ID: {}", thread_id);
            return false;
        }

        if thread_id == emu.current_thread_id {
            return true; // Already on this thread
        }

        // Switch to new thread (FPU state is inside the ArchThreadState enum,
        // so it moves with the thread automatically)
        emu.current_thread_id = thread_id;

        // Don't set force_reload - we want the thread to continue from its current position
        // force_reload would prevent IP advancement which causes instructions to execute twice

        /*log::trace!(
            "Switched to thread {} (ID: 0x{:x})",
            thread_id,
            emu.threads[thread_id].id
        );*/

        true
    }

    /// Execute a single instruction for a specific thread.
    /// Uses the arch-dispatched `decode_and_execute()` and `advance_pc()` on Emu.
    /// The pre- and post-instruction hooks are delivered by the
    /// `decode_and_execute_*` path itself, so this function does not fire the
    /// post-hook again.
    pub fn execute_thread_instruction(emu: &mut Emu, thread_id: usize) -> bool {
        // Switch to target thread if needed
        if emu.current_thread_id != thread_id && !Self::switch_to_thread(emu, thread_id) {
            return false;
        }

        // Decode and execute (delivers pre- and post-hooks exactly once).
        let pc = emu.pc();
        let (sz, result_ok) = emu.decode_and_execute();
        if !result_ok && emu.cfg.arch.is_x86() && emu.resume_x86_exception_handler(pc) {
            return emu.check_execution_stop().is_ok();
        }
        if sz == 0 {
            return false;
        }

        // Advance instruction pointer
        if result_ok || emu.force_reload {
            emu.advance_pc(sz);
        }

        // Mirror the single-threaded loop's stop checks so a memory-limit/API
        // stop ends the multi-threaded run instead of spinning on the next
        // step. Matches run_single_threaded_x86 / _aarch64.
        result_ok && emu.check_execution_stop().is_ok()
    }

    /// Main thread scheduling step - replaces the complex logic in step()
    pub fn step_with_scheduling(emu: &mut Emu) -> bool {
        emu.pos += 1;

        // Check exit condition
        if emu.cfg.exit_position != 0 && emu.pos == emu.cfg.exit_position {
            log::trace!("Exit position reached");
            Self::handle_exit(emu);
            return false;
        }

        // If only one thread, execute it directly
        if emu.threads.len() == 1 {
            if Self::is_thread_runnable(emu, 0) {
                return Self::execute_thread_instruction(emu, 0);
            } else {
                log::error!("Single thread is not runnable");
                return false;
            }
        }

        // Multi-threaded execution with scheduling

        // First, try to continue with current thread if it's still runnable
        if Self::is_thread_runnable(emu, emu.current_thread_id) {
            // Give current thread another timeslice
            return Self::execute_thread_instruction(emu, emu.current_thread_id);
        }

        // Current thread can't run, find another
        for i in 1..emu.threads.len() {
            let thread_idx = (emu.current_thread_id + i) % emu.threads.len();
            if Self::is_thread_runnable(emu, thread_idx) {
                log::debug!(
                    "Switching from thread {} to {}",
                    emu.current_thread_id,
                    thread_idx
                );
                return Self::execute_thread_instruction(emu, thread_idx);
            }
        }

        // No threads are immediately runnable - try advancing time
        if Self::advance_to_next_wake(emu) {
            // Time advanced, try again
            return Self::step_with_scheduling(emu);
        }

        // All threads are blocked
        Self::log_thread_states(emu);
        log::error!("All threads are blocked or suspended");
        false
    }

    /// Handle emulator exit
    fn handle_exit(emu: &mut Emu) {
        if emu.cfg.dump_on_exit
            && let Some(fname) = emu.cfg.dump_filename.as_deref()
            && let Err(e) = Serialization::dump(emu, fname)
        {
            log::error!("dump failed: {e}");
        }

        if let Some(f) = emu.trace_file.as_mut()
            && let Err(e) = f.flush()
        {
            log::warn!("failed to flush trace file: {}", e);
        }
    }
}
