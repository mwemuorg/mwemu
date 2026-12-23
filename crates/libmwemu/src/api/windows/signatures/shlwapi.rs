use super::{Contract, Layout};

contracts! {
    Shlwapi frames {
        IsOS | PathAddBackslashA | PathAddBackslashW | PathFileExistsA | PathFileExistsW
        | PathFindExtensionA | PathFindExtensionW | PathFindFileNameA | PathFindFileNameW
        | PathFindNextComponentA | PathFindNextComponentW | PathGetDriveNumberA
        | PathGetDriveNumberW | PathIsFileSpecA | PathIsFileSpecW | PathIsLFNFileSpecA
        | PathIsLFNFileSpecW | PathIsRelativeA | PathIsRelativeW | PathIsRootA | PathIsRootW
        | PathIsUNCA | PathIsUNCServerA | PathIsUNCServerShareA | PathIsUNCServerShareW
        | PathIsUNCServerW | PathIsUNCW | PathIsURLA | PathIsURLW | PathQuoteSpacesA
        | PathQuoteSpacesW | PathRemoveBackslashA | PathRemoveBackslashW | PathRemoveBlanksA
        | PathRemoveBlanksW | PathRemoveExtensionA | PathRemoveExtensionW | PathRemoveFileSpecA
        | PathRemoveFileSpecW | PathSkipRootA | PathSkipRootW | PathStripPathA | PathStripPathW
        | PathStripToRootA | PathStripToRootW | PathUnquoteSpacesA | PathUnquoteSpacesW
        | StrToIntA | StrToIntW => Layout::stdcall(1),
        PathAddExtensionA | PathAddExtensionW | PathAppendA | PathAppendW | PathCanonicalizeA
        | PathCanonicalizeW | PathIsContentTypeA | PathIsContentTypeW | PathIsPrefixA
        | PathIsPrefixW | PathIsSameRootA | PathIsSameRootW | PathMatchSpecA | PathMatchSpecW
        | PathRenameExtensionA | PathRenameExtensionW | StrCSpnA | StrCSpnIA | StrCSpnIW
        | StrCSpnW | StrChrA | StrChrIA | StrChrIW | StrChrW | StrCmpCA | StrCmpCW | StrPBrkA | StrPBrkW | StrSpnA
        | StrSpnW | StrStrA | StrStrIA | StrStrIW | StrStrW | StrTrimA | StrTrimW => Layout::stdcall(2),
        PathCombineA | PathCombineW | PathFindSuffixArrayA | PathFindSuffixArrayW
        | PathMatchSpecExA | PathMatchSpecExW | StrCmpNA | StrCmpNIA | StrCmpNIW | StrCmpNW
        | StrRChrA | StrRChrIA | StrRChrIW | StrRChrW | StrRStrIA | StrRStrIW => Layout::stdcall(3),
    }
}
