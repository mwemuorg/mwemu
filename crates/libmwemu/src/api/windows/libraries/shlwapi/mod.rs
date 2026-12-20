use crate::winapi::catalog::windows_exports;
use crate::winapi::common::files;
use crate::winapi::common::shell_strings;
use crate::winapi::common::shell_strings::Search;
use crate::winapi::environment_store::Encoding;

mod path_find_suffix_array;
mod path_is_content_type;

windows_exports! {
    Shlwapi, EXPORTS, {
        StrChrA => shell_strings::search(Encoding::Ansi, false, Search::Character),
        StrChrW => shell_strings::search(Encoding::Wide, false, Search::Character),
        StrChrIA => shell_strings::search(Encoding::Ansi, true, Search::Character),
        StrChrIW => shell_strings::search(Encoding::Wide, true, Search::Character),
        StrStrA => shell_strings::search(Encoding::Ansi, false, Search::Substring),
        StrStrW => shell_strings::search(Encoding::Wide, false, Search::Substring),
        StrStrIA => shell_strings::search(Encoding::Ansi, true, Search::Substring),
        StrStrIW => shell_strings::search(Encoding::Wide, true, Search::Substring),
        StrPBrkA => shell_strings::search(Encoding::Ansi, false, Search::AnyOf),
        StrPBrkW => shell_strings::search(Encoding::Wide, false, Search::AnyOf),
        StrSpnA => shell_strings::search(Encoding::Ansi, false, Search::Span),
        StrSpnW => shell_strings::search(Encoding::Wide, false, Search::Span),
        StrCSpnA => shell_strings::search(Encoding::Ansi, false, Search::ComplementSpan),
        StrCSpnW => shell_strings::search(Encoding::Wide, false, Search::ComplementSpan),
        StrCSpnIA => shell_strings::search(Encoding::Ansi, true, Search::ComplementSpan),
        StrCSpnIW => shell_strings::search(Encoding::Wide, true, Search::ComplementSpan),
        StrRChrA => shell_strings::reverse_search(Encoding::Ansi, false, Search::Character),
        StrRChrW => shell_strings::reverse_search(Encoding::Wide, false, Search::Character),
        StrRChrIA => shell_strings::reverse_search(Encoding::Ansi, true, Search::Character),
        StrRChrIW => shell_strings::reverse_search(Encoding::Wide, true, Search::Character),
        StrRStrIA => shell_strings::reverse_search(Encoding::Ansi, true, Search::Substring),
        StrRStrIW => shell_strings::reverse_search(Encoding::Wide, true, Search::Substring),
        StrCmpNA => shell_strings::compare_bounded(Encoding::Ansi, false),
        StrCmpNW => shell_strings::compare_bounded(Encoding::Wide, false),
        StrCmpNIA => shell_strings::compare_bounded(Encoding::Ansi, true),
        StrCmpNIW => shell_strings::compare_bounded(Encoding::Wide, true),
        StrTrimA => shell_strings::trim(false),
        StrTrimW => shell_strings::trim(true),
        PathIsContentTypeA => path_is_content_type::invoke(false),
        PathIsContentTypeW => path_is_content_type::invoke(true),
        PathFindSuffixArrayW => path_find_suffix_array::invoke(true),
        PathFindSuffixArrayA => path_find_suffix_array::invoke(false),
        PathFileExistsA => files::query_attributes(false, files::FileQuery::Exists),
        PathFileExistsW => files::query_attributes(true, files::FileQuery::Exists),
    }
}
