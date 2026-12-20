use super::{layout::*, read, write};
use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::catalog::windows_exports;
use crate::winapi::common::memory::{writable_pointer, write_pointer};
use crate::winapi::environment_store::Encoding::Wide;
use crate::windows::constants::{errors::*, files::*};

fn pointer_outputs(emu: &mut Emu, outputs: &[(u64, u64)]) -> Result<(), u64> {
    if outputs
        .iter()
        .any(|(p, _)| *p != 0 && !writable_pointer(emu, *p))
    {
        return Err(E_POINTER);
    }
    for &(p, v) in outputs {
        if p != 0 {
            write_pointer(emu, p, v);
        }
    }
    Ok(())
}

fn backslash(emu: &mut Emu, call: WindowsAbi, add: bool, extended: bool) -> ApiResult {
    let address = call.arg(emu, 0)?;
    let cap = call.arg(emu, 1)? as usize;
    let (end, remaining) = if extended {
        (call.arg(emu, 2)?, call.arg(emu, 3)?)
    } else {
        (0, 0)
    };
    let result = (|| {
        pointer_outputs(emu, &[(end, 0), (remaining, 0)])?;
        let mut p = read(emu, address, Wide, cap)?;
        let mut end_index = p.len();
        let changed = if add {
            if !p.is_empty() && p.last() != Some(&SLASH) {
                p.push(SLASH);
                end_index = p.len();
                true
            } else {
                false
            }
        } else if p.last() == Some(&SLASH) {
            end_index -= 1;
            if is_root(&p) {
                false
            } else {
                p.pop();
                true
            }
        } else {
            false
        };
        if changed {
            write(emu, address, Wide, cap, &p)?;
        }
        pointer_outputs(
            emu,
            &[
                (end, address + 2 * end_index as u64),
                (remaining, (cap - end_index) as u64),
            ],
        )?;
        Ok(if changed { S_OK } else { S_FALSE })
    })();

    Ok(ApiExit::Return(result.unwrap_or_else(|hr| hr)))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Component {
    Extension,
    Root,
    Unc,
}

fn find_component(emu: &mut Emu, call: WindowsAbi, operation: Component) -> ApiResult {
    let find_ext = operation == Component::Extension;
    let address = call.arg(emu, 0)?;

    let cap = if find_ext {
        call.arg(emu, 1)? as usize
    } else {
        PATHCCH_MAX_CCH
    };
    let output = call.arg(emu, if find_ext { 2 } else { 1 })?;
    let result = (|| {
        if output == 0 && operation != Component::Unc {
            return Err(HRESULT_E_INVALID_ARG);
        }
        pointer_outputs(emu, &[(output, 0)])?;
        if find_ext && (cap == 0 || cap > PATHCCH_MAX_CCH) {
            return Err(HRESULT_E_INVALID_ARG);
        }
        let p = read(emu, address, Wide, cap).map_err(|_| HRESULT_E_INVALID_ARG)?;
        let index = match operation {
            Component::Extension => Some(extension(&p)),
            Component::Root => root(&p),
            _ => unc(&p),
        }
        .ok_or(HRESULT_E_INVALID_ARG)?;
        pointer_outputs(emu, &[(output, address + 2 * index as u64)])?;
        Ok(S_OK)
    })();
    let value = if operation == Component::Unc {
        u64::from(result.is_ok())
    } else {
        result.unwrap_or_else(|hr| hr)
    };

    Ok(ApiExit::Return(value))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Edit {
    Add,
    AddExtension,
    RenameExtension,
    RemoveExtension,
    RemoveFileSpec,
    StripPrefix,
    StripToRoot,
}

fn edit_component(emu: &mut Emu, call: WindowsAbi, operation: Edit) -> ApiResult {
    let extra = matches!(operation, Edit::AddExtension | Edit::RenameExtension);
    let address = call.arg(emu, 0)?;
    let cap = call.arg(emu, 1)? as usize;

    let suffix = if extra { call.arg(emu, 2)? } else { 0 };
    let result = (|| {
        if cap == 0 || cap > PATHCCH_MAX_CCH {
            return Err(HRESULT_E_INVALID_ARG);
        }
        let mut p = read(emu, address, Wide, cap)?;
        if extra {
            let mut ext = read(emu, suffix, Wide, PATHCCH_MAX_CCH)?;
            if ext.first() == Some(&DOT) {
                ext.remove(0);
            }
            if ext.iter().any(|c| [DOT, SPACE, SLASH].contains(c)) {
                return Err(HRESULT_E_INVALID_ARG);
            }
            let at = extension(&p);
            if operation == Edit::AddExtension && at < p.len() {
                return Ok(S_FALSE);
            }
            p.truncate(at);
            if !ext.is_empty() {
                p.push(DOT);
                p.extend(ext);
            }
        } else if operation == Edit::StripPrefix {
            let Some(value) = strip_prefix(&p) else {
                return Ok(S_FALSE);
            };
            p = value;
        } else {
            let len = match operation {
                Edit::RemoveExtension => extension(&p),
                Edit::RemoveFileSpec => remove_spec(&p),
                _ => {
                    let Some(mut n) = root(&p) else {
                        write(emu, address, Wide, cap, &[])?;
                        return Err(HRESULT_E_INVALID_ARG);
                    };
                    if unc(&p).is_some() && n > 2 && p.get(n - 1) == Some(&SLASH) {
                        n -= 1;
                    }
                    n
                }
            };
            if len == p.len() {
                return Ok(S_FALSE);
            }
            p.truncate(len);
        }
        write(emu, address, Wide, cap, &p)?;
        Ok(S_OK)
    })();

    Ok(ApiExit::Return(result.unwrap_or_else(|e| e)))
}

fn build_path(
    emu: &mut Emu,
    call: WindowsAbi,
    append: bool,
    combined: bool,
    extended: bool,
) -> ApiResult {
    let output = call.arg(emu, 0)?;
    let cap = call.arg(emu, 1)? as usize;
    let first = call.arg(emu, 2)?;

    let second = if combined { call.arg(emu, 3)? } else { 0 };

    let flags = if extended {
        call.arg_u32(emu, 3 + usize::from(combined))?
    } else {
        0
    };
    let result = (|| {
        if output == 0 || cap == 0 || cap > PATHCCH_MAX_CCH {
            return Err(HRESULT_E_INVALID_ARG);
        }
        if flags != 0 {
            return Err(E_NOTIMPL);
        }
        if first == 0 && second == 0 && !append {
            return Err(HRESULT_E_INVALID_ARG);
        }
        let a = if first != 0 {
            read(emu, first, Wide, PATHCCH_MAX_CCH)?
        } else {
            Vec::new()
        };
        let text = if append {
            combine(&read(emu, output, Wide, cap)?, &a, true)
        } else if combined {
            let b = if second != 0 {
                read(emu, second, Wide, PATHCCH_MAX_CCH)?
            } else {
                Vec::new()
            };
            combine(&a, &b, false)
        } else {
            canonicalize(&a)
        };
        if let Err(hr) = write(emu, output, Wide, cap, &text) {
            if !append && emu.maps.validate_write_range(output, 2) {
                emu.maps.write_word(output, 0);
            }
            return Err(hr);
        }
        Ok(S_OK)
    })();

    Ok(ApiExit::Return(result.unwrap_or_else(|e| e)))
}

fn test_root(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let ptr = call.arg(emu, 0)?;
    let result = read(emu, ptr, Wide, PATHCCH_MAX_CCH).is_ok_and(|p| is_root(&p));

    Ok(ApiExit::Return(u64::from(result)))
}

windows_exports! {
    KernelBase, EXPORTS, {
        PathCchAddBackslash => backslash(true, false) trace(),
        PathCchAddBackslashEx => backslash(true, true) trace(),
        PathCchRemoveBackslash => backslash(false, false) trace(),
        PathCchRemoveBackslashEx => backslash(false, true) trace(),
        PathCchAdd => edit_component(Edit::Add) trace(),
        PathCchSkipRoot => find_component(Component::Root) trace(),
        PathCchFindExtension => find_component(Component::Extension) trace(),
        PathIsUNCEx => find_component(Component::Unc) trace(),
        PathCchAddExtension => edit_component(Edit::AddExtension) trace(),
        PathCchRenameExtension => edit_component(Edit::RenameExtension) trace(),
        PathCchRemoveExtension => edit_component(Edit::RemoveExtension) trace(),
        PathCchRemoveFileSpec => edit_component(Edit::RemoveFileSpec) trace(),
        PathCchStripPrefix => edit_component(Edit::StripPrefix) trace(),
        PathCchStripToRoot => edit_component(Edit::StripToRoot) trace(),
        PathCchAppend => build_path(true, false, false) trace(),
        PathCchAppendEx => build_path(true, false, true) trace(),
        PathCchCanonicalize => build_path(false, false, false) trace(),
        PathCchCanonicalizeEx => build_path(false, false, true) trace(),
        PathCchCombine => build_path(false, true, false) trace(),
        PathCchCombineEx => build_path(false, true, true) trace(),
        PathCchIsRoot => test_root() trace(),
    } unsupported {
        "PathAllocCanonicalize",
        "PathAllocCombine",
        "PathCreateFromUrlAlloc",
        "PathIsValidCharA",
        "PathIsValidCharW",
    }
}
