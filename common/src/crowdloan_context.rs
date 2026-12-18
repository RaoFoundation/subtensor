environmental::environmental!(FINALIZING_CROWDLOAN: bool);

pub fn is_finalizing() -> bool {
    FINALIZING_CROWDLOAN::with(|active| *active).unwrap_or(false)
}

pub fn with_finalization<R>(dispatch: impl FnOnce() -> R) -> R {
    FINALIZING_CROWDLOAN::using_once(&mut true, dispatch)
}
