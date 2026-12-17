use super::layout;

#[derive(Debug)]
#[repr(C)]
pub(crate) struct ExceptionPointers<Pointer> {
    pub exception_record: Pointer,
    pub context_record: Pointer,
}

layout::fields! {
    ExceptionPointers<Pointer> { exception_record, context_record }
}
