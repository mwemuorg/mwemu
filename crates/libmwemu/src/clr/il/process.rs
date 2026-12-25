//! Managed process creation and cooperative waits for direct guest executables.

use super::{
    CALL, CALLVIRT, ELEMENT_TYPE_BOOLEAN as BOOL, ELEMENT_TYPE_CLASS as CLASS,
    ELEMENT_TYPE_STRING as STRING, NEWOBJ, Runtime, Stack, Value, io::utf16, pop,
};
use crate::clr::{CliResult, ELEMENT_TYPE_VOID as VOID, INSTANCE, metadata::Member};
use crate::winapi::{common::process, log_api};

const MAX_START_INFOS: usize = 64;

pub(super) struct StartInfo<'a> {
    file: &'a [u8],
    arguments: &'a [u8],
    directory: &'a [u8],
    shell: bool,
}

impl<'a> Runtime<'_, 'a> {
    fn start_info(&mut self, value: Value<'a>) -> CliResult<&mut StartInfo<'a>> {
        let Value::StartInfo(id) = value else {
            return Err("expected process start information");
        };
        self.start_infos
            .get_mut(id)
            .ok_or("invalid process start information")
    }

    fn start_process(&mut self, value: Value<'a>) -> CliResult<u32> {
        let info = self.start_info(value)?;
        let name = utf16(info.file)?;
        let args = utf16(info.arguments)?;
        let cwd = utf16(info.directory)?;
        let shell = info.shell;
        if name.is_empty()
            || name.contains(['"', '\0'])
            || args.contains('\0')
            || cwd.contains('\0')
        {
            return Err("invalid process arguments");
        }
        // Only the default open action on an absolute executable can be reduced
        // to an image launch. No shell, registered file associations or host commands.
        if shell
            && (!name.to_ascii_lowercase().ends_with(".exe")
                || !matches!(name.as_bytes(), [c, b':', b'\\' | b'/', ..] if c.is_ascii_alphabetic()))
        {
            return Err("unsupported shell action");
        }
        let mut command = format!("\"{name}\"");
        if !args.is_empty() {
            command.push(' ');
            command.push_str(&args);
        }
        let child = process::prepare_child(
            self.emu,
            &name,
            command,
            (!cwd.is_empty()).then_some(cwd.as_str()),
        )
        .map_err(|_| "failed to prepare guest process")?;
        let pid = child.pid;
        self.emu.handle_management.register_child(child);
        let emu = &*self.emu;
        log_api!(emu, "Process.Start pid={pid} shell={shell}");
        Ok(pid)
    }

    fn wait_for_exit(&mut self, pid: u32) -> CliResult<()> {
        let child = self
            .emu
            .handle_management
            .child(pid)
            .ok_or("invalid guest process")?;
        if child.exit_code.is_some() {
            return Ok(());
        }
        let remaining = self.step_limit.saturating_sub(self.steps) as u64;
        if remaining == 0 || self.expired() {
            return Err("no budget for guest process");
        }
        let before = self.emu.instruction_count;
        let saved = self
            .emu
            .cfg
            .max_instructions
            .replace(before.saturating_add(remaining));
        let done = process::run_child(self.emu, pid);
        self.emu.cfg.max_instructions = saved;
        let spent = self.emu.instruction_count.saturating_sub(before);
        self.step_limit = self
            .step_limit
            .saturating_sub(spent.min(remaining) as usize);
        if !done || spent > remaining || self.expired() {
            return Err("guest process did not finish within limits");
        }
        let emu = &*self.emu;
        let code = emu
            .handle_management
            .child(pid)
            .and_then(|c| c.exit_code)
            .ok_or("missing process exit")?;
        log_api!(
            emu,
            "Process.WaitForExit pid={pid} exit={code} instructions={spent}"
        );
        Ok(())
    }

    pub(super) fn process_call(
        &mut self,
        opcode: u8,
        member: Member<'a>,
        stack: &mut Stack<'a>,
    ) -> CliResult<()> {
        match (opcode, member.class, member.name, member.signature) {
            (NEWOBJ, "ProcessStartInfo", ".ctor", [INSTANCE, 0, VOID]) => {
                if self.start_infos.len() >= MAX_START_INFOS {
                    return Err("process start information limit");
                }
                stack.push(Value::StartInfo(self.start_infos.len()));
                self.start_infos.push(StartInfo {
                    file: &[],
                    arguments: &[],
                    directory: &[],
                    shell: true,
                });
            }
            (CALLVIRT, "ProcessStartInfo", setter, [INSTANCE, 1, VOID, STRING]) => {
                let text = match pop(stack)? {
                    Value::Text(t) => t,
                    Value::Null => &[],
                    _ => return Err("expected process property string"),
                };
                let info = self.start_info(pop(stack)?)?;
                match setter {
                    "set_FileName" => info.file = text,
                    "set_Arguments" => info.arguments = text,
                    "set_WorkingDirectory" => info.directory = text,
                    _ => return Err("unsupported process property"),
                }
            }
            (CALLVIRT, "ProcessStartInfo", "set_UseShellExecute", [INSTANCE, 1, VOID, BOOL]) => {
                let enabled = pop(stack)?.integer()? != 0;
                self.start_info(pop(stack)?)?.shell = enabled;
            }
            (CALL, "Process", "Start", [0, 1, CLASS, types @ ..]) => {
                let [CLASS, ty @ ..] =
                    self.module
                        .tables
                        .class_prefix(types, "System.Diagnostics", "Process")?
                else {
                    return Err("invalid process return type");
                };
                self.module
                    .tables
                    .require_class(ty, "System.Diagnostics", "ProcessStartInfo")?;
                let pid = self.start_process(pop(stack)?)?;
                stack.push(Value::Process(pid));
            }
            (CALLVIRT, "Process", "WaitForExit", [INSTANCE, 0, VOID]) => {
                let Value::Process(pid) = pop(stack)? else {
                    return Err("expected process");
                };
                self.wait_for_exit(pid)?;
            }
            _ => return Err("unsupported managed process method"),
        }
        Ok(())
    }
}
