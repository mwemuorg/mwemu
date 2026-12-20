use super::{MAX_PATH, layout::*, read, write};
use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::catalog::windows_exports;
use crate::winapi::environment_store::Encoding;
use crate::windows::constants::errors::*;

fn ascii_fold(u: u16) -> u16 {
    u8::try_from(u).map_or(u, |v| u16::from(v.to_ascii_lowercase()))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PathQuery {
    FindExtension,
    FindFileName,
    FindNextComponent,
    GetDriveNumber,
    IsFileSpec,
    IsLfnFileSpec,
    IsRelative,
    IsRoot,
    IsUnc,
    IsUncServer,
    IsUncServerShare,
    IsUrl,
    SkipRoot,
}

fn query(emu: &mut Emu, call: WindowsAbi, op: PathQuery, codec: Encoding) -> ApiResult {
    let addr = call.arg(emu, 0)?;
    let result = read(emu, addr, codec, MAX_PATH)
        .map(|p| {
            let pointer = |index: usize| addr + (index * codec.width()) as u64;
            match op {
                PathQuery::GetDriveNumber => drive(&p).map_or(u32::MAX.into(), u64::from),
                PathQuery::FindExtension => pointer(extension(&p)),
                PathQuery::FindFileName => pointer(filename(&p)),
                PathQuery::FindNextComponent if p.is_empty() => 0,
                PathQuery::FindNextComponent => {
                    pointer(p.iter().position(|u| *u == SLASH).map_or(p.len(), |i| {
                        i + 1 + usize::from(p.get(i + 1) == Some(&SLASH))
                    }))
                }
                PathQuery::SkipRoot => {
                    if drive(&p).is_some() && p.get(2) != Some(&SLASH)
                        || p.first() == Some(&SLASH) && !p.starts_with(&[SLASH, SLASH])
                    {
                        0
                    } else {
                        root(&p).map_or(0, pointer)
                    }
                }
                PathQuery::IsFileSpec => {
                    u64::from(!p.contains(&SLASH) && !p.contains(&(b':' as u16)))
                }
                PathQuery::IsRelative => {
                    u64::from(p.first() != Some(&SLASH) && drive(&p).is_none())
                }
                PathQuery::IsRoot => u64::from(is_root(&p)),
                PathQuery::IsUnc => u64::from(p.starts_with(&[SLASH, SLASH])),
                PathQuery::IsUncServer => {
                    u64::from(p.starts_with(&[SLASH, SLASH]) && !p[2..].contains(&SLASH))
                }
                PathQuery::IsUncServerShare => u64::from(
                    p.starts_with(&[SLASH, SLASH])
                        && p[2..].iter().filter(|c| **c == SLASH).count() == 1
                        && p.last() != Some(&SLASH),
                ),
                PathQuery::IsLfnFileSpec => {
                    let mut parts = p.split(|c| *c == DOT);
                    u64::from(
                        p.contains(&SPACE)
                            || parts.next().is_some_and(|base| base.len() > 8)
                            || parts.next().is_some_and(|ext| ext.len() > 3)
                            || parts.next().is_some(),
                    )
                }
                PathQuery::IsUrl => {
                    u64::from(p.iter().position(|c| *c == b':' as u16).is_some_and(|i| {
                        i > 1
                            && p[..i].iter().all(|c| {
                                u8::try_from(*c)
                                    .is_ok_and(|b| b.is_ascii_alphanumeric() || b"+-.".contains(&b))
                            })
                    }))
                }
            }
        })
        .unwrap_or_else(|_| match op {
            PathQuery::GetDriveNumber => u32::MAX.into(),
            PathQuery::IsRelative => 1,
            _ => 0,
        });

    Ok(ApiExit::Return(result))
}

fn match_spec(s: &[u16], pat: &[u16]) -> bool {
    if pat == [b'*' as u16, DOT, b'*' as u16] {
        return true;
    }
    let (mut i, mut j, mut retry, mut star) = (0, 0, 0, None);
    while i < s.len() {
        if j < pat.len() && (pat[j] == b'?' as u16 || ascii_fold(s[i]) == ascii_fold(pat[j])) {
            i += 1;
            j += 1;
        } else if pat.get(j) == Some(&(b'*' as u16)) {
            star = Some(j + 1);
            retry = i;
            j += 1;
        } else if let Some(offset) = star {
            retry += 1;
            i = retry;
            j = offset;
        } else {
            return false;
        }
    }
    pat[j..].iter().all(|u| *u == b'*' as u16)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Comparison {
    IsPrefix,
    IsSameRoot,
    MatchSpec,
    MatchSpecEx,
}

fn compare_paths(
    emu: &mut Emu,
    call: WindowsAbi,
    op: Comparison,
    codec: Encoding,
    extended: bool,
) -> ApiResult {
    let first = call.arg(emu, 0)?;
    let second = call.arg(emu, 1)?;

    let flags = if extended { call.arg_u32(emu, 2)? } else { 0 };
    let result = (|| {
        let a = read(emu, first, codec, MAX_PATH)?;
        let b = read(emu, second, codec, MAX_PATH)?;
        let yes = match op {
            Comparison::IsSameRoot => root(&a).zip(root(&b)).is_some_and(|(i, j)| {
                a[..i]
                    .iter()
                    .copied()
                    .map(ascii_fold)
                    .eq(b[..j].iter().copied().map(ascii_fold))
            }),
            Comparison::IsPrefix => {
                !a.is_empty()
                    && a.len() <= b.len()
                    && a.iter()
                        .zip(&b)
                        .all(|(&x, &y)| ascii_fold(x) == ascii_fold(y))
                    && (a.len() == b.len()
                        || a.last() == Some(&SLASH)
                        || b.get(a.len()) == Some(&SLASH))
            }
            _ => {
                if flags > 1 {
                    return Err(E_NOTIMPL);
                }
                if extended && flags == 0 {
                    match_spec(&a, &b)
                } else {
                    b.split(|c| *c == b';' as u16).any(|pattern| {
                        match_spec(
                            &a,
                            &pattern[pattern
                                .iter()
                                .position(|v| *v != SPACE)
                                .unwrap_or(pattern.len())..],
                        )
                    })
                }
            }
        };
        Ok(if extended {
            if yes { S_OK } else { S_FALSE }
        } else {
            u64::from(yes)
        })
    })();

    Ok(ApiExit::Return(
        result.unwrap_or_else(|e| if extended { e } else { 0 }),
    ))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Build {
    Append,
    Canonicalize,
    Combine,
}

fn build(emu: &mut Emu, call: WindowsAbi, op: Build, codec: Encoding) -> ApiResult {
    let out = call.arg(emu, 0)?;
    let a = call.arg(emu, 1)?;
    let b = if op == Build::Combine {
        call.arg(emu, 2)?
    } else {
        0
    };
    let result = (|| {
        let text = match op {
            Build::Combine => {
                if a == 0 && b == 0 {
                    return Err(HRESULT_E_INVALID_ARG);
                }
                let a = if a == 0 {
                    Vec::new()
                } else {
                    read(emu, a, codec, MAX_PATH)?
                };
                let b = if b == 0 {
                    Vec::new()
                } else {
                    read(emu, b, codec, MAX_PATH)?
                };
                combine(&a, &b, false)
            }
            Build::Append => combine(
                &read(emu, out, codec, MAX_PATH)?,
                &read(emu, a, codec, MAX_PATH)?,
                true,
            ),
            _ => canonicalize(&read(emu, a, codec, MAX_PATH)?),
        };
        write(emu, out, codec, MAX_PATH, &text)?;
        Ok(if op == Build::Combine { out } else { 1 })
    })();

    Ok(ApiExit::Return(result.unwrap_or(0)))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Edit {
    AddBackslash,
    AddExtension,
    QuoteSpaces,
    RemoveBackslash,
    RemoveBlanks,
    RemoveExtension,
    RemoveFileSpec,
    RenameExtension,
    StripPath,
    StripToRoot,
    UnquoteSpaces,
}

fn edit_path(
    emu: &mut Emu,
    call: WindowsAbi,
    op: Edit,
    codec: Encoding,
    has_ext: bool,
) -> ApiResult {
    let addr = call.arg(emu, 0)?;

    let ext = if has_ext { call.arg(emu, 1)? } else { 0 };
    let result: Result<u64, u64> = (|| {
        let mut p = read(emu, addr, codec, MAX_PATH)?;
        let mut ret = 1;
        match op {
            Edit::AddBackslash => {
                if !p.is_empty() && p.last() != Some(&SLASH) {
                    p.push(SLASH);
                }
                ret = addr + (p.len() * codec.width()) as u64;
            }
            Edit::RemoveBackslash => {
                let last = p.len().saturating_sub(1);
                if p.last() == Some(&SLASH) && !is_root(&p) {
                    p.pop();
                }
                ret = addr + (last * codec.width()) as u64;
            }
            Edit::RemoveExtension => p.truncate(extension(&p)),
            Edit::AddExtension | Edit::RenameExtension => {
                let i = extension(&p);
                if op == Edit::AddExtension && i != p.len() {
                    return Ok(0);
                }
                let ext = if ext == 0 && op == Edit::AddExtension {
                    ".exe".encode_utf16().collect()
                } else {
                    read(emu, ext, codec, MAX_PATH)?
                };
                p.truncate(i);
                p.extend(ext);
            }
            Edit::RemoveFileSpec => {
                let i = remove_spec(&p);
                ret = u64::from(i != p.len());
                p.truncate(i);
            }
            Edit::StripToRoot => {
                let i = root(&p).unwrap_or(0);
                ret = u64::from(i != 0);
                p.truncate(i);
            }
            Edit::StripPath => {
                let i = filename(&p);
                p.drain(..i);
            }
            Edit::RemoveBlanks => {
                let start = p.iter().position(|c| *c != SPACE).unwrap_or(p.len());
                p.drain(..start);
                p.truncate(p.iter().rposition(|c| *c != SPACE).map_or(0, |i| i + 1));
            }
            Edit::QuoteSpaces => {
                if !p.contains(&SPACE) {
                    return Ok(0);
                }
                p.insert(0, b'"' as u16);
                p.push(b'"' as u16);
            }
            Edit::UnquoteSpaces
                if p.len() >= 2 && p.first() == Some(&(b'"' as u16)) && p.last() == p.first() =>
            {
                p.remove(0);
                p.pop();
            }
            _ => {}
        }
        write(emu, addr, codec, MAX_PATH, &p)?;
        Ok(ret)
    })();

    if !matches!(
        op,
        Edit::RemoveExtension | Edit::StripPath | Edit::RemoveBlanks | Edit::UnquoteSpaces
    ) {
        return Ok(ApiExit::Return(result.unwrap_or(0)));
    }
    Ok(ApiExit::Void)
}

windows_exports! {
    Shlwapi, EXPORTS, {
        PathGetDriveNumberA => query(PathQuery::GetDriveNumber, Encoding::Ansi) trace(),
        PathGetDriveNumberW => query(PathQuery::GetDriveNumber, Encoding::Wide) trace(),
        PathFindExtensionA => query(PathQuery::FindExtension, Encoding::Ansi) trace(),
        PathFindExtensionW => query(PathQuery::FindExtension, Encoding::Wide) trace(),
        PathFindFileNameA => query(PathQuery::FindFileName, Encoding::Ansi) trace(),
        PathFindFileNameW => query(PathQuery::FindFileName, Encoding::Wide) trace(),
        PathFindNextComponentA => query(PathQuery::FindNextComponent, Encoding::Ansi) trace(),
        PathFindNextComponentW => query(PathQuery::FindNextComponent, Encoding::Wide) trace(),
        PathSkipRootA => query(PathQuery::SkipRoot, Encoding::Ansi) trace(),
        PathSkipRootW => query(PathQuery::SkipRoot, Encoding::Wide) trace(),
        PathIsFileSpecA => query(PathQuery::IsFileSpec, Encoding::Ansi) trace(),
        PathIsFileSpecW => query(PathQuery::IsFileSpec, Encoding::Wide) trace(),
        PathIsLFNFileSpecA => query(PathQuery::IsLfnFileSpec, Encoding::Ansi) trace(),
        PathIsLFNFileSpecW => query(PathQuery::IsLfnFileSpec, Encoding::Wide) trace(),
        PathIsRelativeA => query(PathQuery::IsRelative, Encoding::Ansi) trace(),
        PathIsRelativeW => query(PathQuery::IsRelative, Encoding::Wide) trace(),
        PathIsRootA => query(PathQuery::IsRoot, Encoding::Ansi) trace(),
        PathIsRootW => query(PathQuery::IsRoot, Encoding::Wide) trace(),
        PathIsUNCA => query(PathQuery::IsUnc, Encoding::Ansi) trace(),
        PathIsUNCW => query(PathQuery::IsUnc, Encoding::Wide) trace(),
        PathIsUNCServerA => query(PathQuery::IsUncServer, Encoding::Ansi) trace(),
        PathIsUNCServerW => query(PathQuery::IsUncServer, Encoding::Wide) trace(),
        PathIsUNCServerShareA => query(PathQuery::IsUncServerShare, Encoding::Ansi) trace(),
        PathIsUNCServerShareW => query(PathQuery::IsUncServerShare, Encoding::Wide) trace(),
        PathIsURLA => query(PathQuery::IsUrl, Encoding::Ansi) trace(),
        PathIsURLW => query(PathQuery::IsUrl, Encoding::Wide) trace(),
        PathIsPrefixA => compare_paths(Comparison::IsPrefix, Encoding::Ansi, false) trace(),
        PathIsPrefixW => compare_paths(Comparison::IsPrefix, Encoding::Wide, false) trace(),
        PathIsSameRootA => compare_paths(Comparison::IsSameRoot, Encoding::Ansi, false) trace(),
        PathIsSameRootW => compare_paths(Comparison::IsSameRoot, Encoding::Wide, false) trace(),
        PathMatchSpecA => compare_paths(Comparison::MatchSpec, Encoding::Ansi, false) trace(),
        PathMatchSpecW => compare_paths(Comparison::MatchSpec, Encoding::Wide, false) trace(),
        PathMatchSpecExA => compare_paths(Comparison::MatchSpecEx, Encoding::Ansi, true) trace(),
        PathMatchSpecExW => compare_paths(Comparison::MatchSpecEx, Encoding::Wide, true) trace(),
        PathAppendA => build(Build::Append, Encoding::Ansi) trace(),
        PathAppendW => build(Build::Append, Encoding::Wide) trace(),
        PathCanonicalizeA => build(Build::Canonicalize, Encoding::Ansi) trace(),
        PathCanonicalizeW => build(Build::Canonicalize, Encoding::Wide) trace(),
        PathCombineA => build(Build::Combine, Encoding::Ansi) trace(),
        PathCombineW => build(Build::Combine, Encoding::Wide) trace(),
        PathAddBackslashA => edit_path(Edit::AddBackslash, Encoding::Ansi, false) trace(),
        PathAddBackslashW => edit_path(Edit::AddBackslash, Encoding::Wide, false) trace(),
        PathRemoveBackslashA => edit_path(Edit::RemoveBackslash, Encoding::Ansi, false) trace(),
        PathRemoveBackslashW => edit_path(Edit::RemoveBackslash, Encoding::Wide, false) trace(),
        PathRemoveFileSpecA => edit_path(Edit::RemoveFileSpec, Encoding::Ansi, false) trace(),
        PathRemoveFileSpecW => edit_path(Edit::RemoveFileSpec, Encoding::Wide, false) trace(),
        PathAddExtensionA => edit_path(Edit::AddExtension, Encoding::Ansi, true) trace(),
        PathAddExtensionW => edit_path(Edit::AddExtension, Encoding::Wide, true) trace(),
        PathRemoveExtensionA => edit_path(Edit::RemoveExtension, Encoding::Ansi, false) trace(),
        PathRemoveExtensionW => edit_path(Edit::RemoveExtension, Encoding::Wide, false) trace(),
        PathRenameExtensionA => edit_path(Edit::RenameExtension, Encoding::Ansi, true) trace(),
        PathRenameExtensionW => edit_path(Edit::RenameExtension, Encoding::Wide, true) trace(),
        PathRemoveBlanksA => edit_path(Edit::RemoveBlanks, Encoding::Ansi, false) trace(),
        PathRemoveBlanksW => edit_path(Edit::RemoveBlanks, Encoding::Wide, false) trace(),
        PathQuoteSpacesA => edit_path(Edit::QuoteSpaces, Encoding::Ansi, false) trace(),
        PathQuoteSpacesW => edit_path(Edit::QuoteSpaces, Encoding::Wide, false) trace(),
        PathUnquoteSpacesA => edit_path(Edit::UnquoteSpaces, Encoding::Ansi, false) trace(),
        PathUnquoteSpacesW => edit_path(Edit::UnquoteSpaces, Encoding::Wide, false) trace(),
        PathStripPathA => edit_path(Edit::StripPath, Encoding::Ansi, false) trace(),
        PathStripPathW => edit_path(Edit::StripPath, Encoding::Wide, false) trace(),
        PathStripToRootA => edit_path(Edit::StripToRoot, Encoding::Ansi, false) trace(),
        PathStripToRootW => edit_path(Edit::StripToRoot, Encoding::Wide, false) trace(),
    } unsupported {
        "PathCommonPrefixA",
        "PathCommonPrefixW",
        "PathParseIconLocationA",
        "PathParseIconLocationW",
        "PathRelativePathToA",
        "PathRelativePathToW",
        "PathSearchAndQualifyA",
        "PathSearchAndQualifyW",
        "PathCreateFromUrlA",
        "PathCreateFromUrlW",
        "PathGetArgsA",
        "PathGetArgsW",
        "PathGetCharTypeA",
        "PathGetCharTypeW",
        "PathUnExpandEnvStringsA",
        "PathUnExpandEnvStringsW",
    }
}
