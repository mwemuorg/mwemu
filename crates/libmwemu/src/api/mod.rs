use crate::api::windows::policy::ApiDisposition;
use crate::emu::Emu;
use crate::err::MwemuError;

pub mod abi;
pub mod banzai;
pub(crate) mod dispatch;
pub mod linux;
pub mod macos;
pub mod printf;
pub mod strconv;
pub mod unix;
pub mod windows;

pub type Handler = fn(&mut Emu, &str);

pub struct HandlerRegistry {
    pub names: &'static [&'static str],
    pub(crate) resolve: fn(&str) -> Option<Handler>,
}

impl HandlerRegistry {
    pub fn find(&self, name: &str) -> Option<Handler> {
        (self.resolve)(name)
    }
}

// Keep exact names and guarded partial models in the same declaration as lookup.
macro_rules! api_handlers {
    (
        $($($name:literal)|+ => $handler:ident $(($($arg:expr),+))?,)*
        $(guarded { $($predicate:path => $guarded:path,)* })?
    ) => {
        $crate::api::HandlerRegistry {
            names: &[$($($name,)+)*],
            resolve: |name| match name {
                $($($name)|+ => Some($crate::api::api_handlers!(@bind $handler $(, $($arg),+)?)),)*
                $($(name if $predicate(name) => Some($guarded),)*)?
                _ => None,
            },
        }
    };
    (@bind $handler:ident) => { $handler };
    (@bind $handler:ident, $($arg:expr),+) => {
        |emu, symbol| $handler(emu, symbol, $($arg),+)
    };
}

pub(crate) use api_handlers;

// Kernel registries, library sections and explicit syscall frames.
macro_rules! dispatch_api {
    (
        $name:expr,
        { $($pattern:pat $(if $guard:expr)? => $handler:expr,)* },
        handled($result:pat) => $handled:expr,
        fallback => $fallback:expr $(,)?
    ) => {
        match $name {
            $($pattern $(if $guard)? => {
                let $result = $handler;
                $handled
            },)*
            _ => $fallback,
        }
    };
    (
        $name:expr, $emu:expr, registry $registry:expr,
        handled($result:pat) => $handled:expr,
        fallback => $fallback:expr $(,)?
    ) => {{
        let name = $name;
        match $registry.find(name) {
            Some(handler) => {
                let $result = handler($emu, name);
                $handled
            }
            None => $fallback,
        }
    }};
    ($emu:expr, $layout:expr => $($handler:ident)::+ ($($arg:expr),* $(,)?)) => {
        ($layout).invoke($emu, |emu, call| $($handler)::+(emu, call $(, $arg)*))
    };

}

pub(crate) use dispatch_api;

impl Emu {
    pub(crate) fn api_stopped(&self) -> bool {
        self.api_policy.stopped() || self.unix_api.stopped()
    }

    pub(crate) fn check_api_stop(&self) -> Result<(), MwemuError> {
        if let Some(outcome) = &self.api_policy.last_outcome
            && let ApiDisposition::Stopped(reason) = outcome.disposition
        {
            return Err(MwemuError::new(&format!(
                "Windows API call stopped at {}!{} at 0x{:x}: {:?}",
                outcome.call.library, outcome.call.name, outcome.call.pc, reason
            )));
        }
        if let Some(fault) = &self.unix_api.fault {
            return Err(MwemuError::new(&format!(
                "Unix API call stopped at {}!{} at 0x{:x}: {:?}",
                fault.call.library, fault.call.name, fault.call.pc, fault.reason
            )));
        }
        if let Some(fault) = &self.unix_api.memory_fault {
            return Err(MwemuError::new(&format!(
                "Unix API memory fault at {}!{} at 0x{:x}: {:?}",
                fault.call.library, fault.call.name, fault.call.pc, fault.error
            )));
        }
        Ok(())
    }
}
