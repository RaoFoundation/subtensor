use napi::bindgen_prelude::{
    self as napi_types, BufferSlice, FromNapiValue, ToNapiValue, TypeName, ValidateNapiValue,
};
use napi::{sys, Env, Result, ValueType};
use std::ops::Deref;
use zeroize::Zeroizing;

/// A `Buffer` argument or result. A result is copied into memory that the
/// JavaScript engine owns, unlike napi's own `Buffer`, which hands Rust memory
/// to Node as an external buffer. Node can free such a buffer on a V8 thread
/// while it shuts down on the main thread, use it after that, and crash the
/// process at exit (`CallbackInfo` in Node's `node_buffer.cc`).
pub struct Buffer(Bytes);

enum Bytes {
    FromJs(napi_types::Buffer),
    /// Wiped when dropped: a result can be a secret key, and only the copy should remain.
    FromRust(Zeroizing<Vec<u8>>),
}

impl From<Vec<u8>> for Buffer {
    fn from(value: Vec<u8>) -> Self {
        Self(Bytes::FromRust(Zeroizing::new(value)))
    }
}

impl From<&[u8]> for Buffer {
    fn from(value: &[u8]) -> Self {
        value.to_vec().into()
    }
}

impl From<Buffer> for Vec<u8> {
    fn from(value: Buffer) -> Self {
        match value.0 {
            Bytes::FromJs(value) => value.into(),
            Bytes::FromRust(mut value) => std::mem::take(&mut *value),
        }
    }
}

impl Deref for Buffer {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        match &self.0 {
            Bytes::FromJs(value) => value,
            Bytes::FromRust(value) => value,
        }
    }
}

impl AsRef<[u8]> for Buffer {
    fn as_ref(&self) -> &[u8] {
        self
    }
}

impl TypeName for Buffer {
    fn type_name() -> &'static str {
        napi_types::Buffer::type_name()
    }

    fn value_type() -> ValueType {
        napi_types::Buffer::value_type()
    }
}

impl ValidateNapiValue for Buffer {
    unsafe fn validate(env: sys::napi_env, value: sys::napi_value) -> Result<sys::napi_value> {
        unsafe { napi_types::Buffer::validate(env, value) }
    }
}

impl FromNapiValue for Buffer {
    unsafe fn from_napi_value(env: sys::napi_env, value: sys::napi_value) -> Result<Self> {
        unsafe { napi_types::Buffer::from_napi_value(env, value) }
            .map(|value| Self(Bytes::FromJs(value)))
    }
}

impl ToNapiValue for Buffer {
    unsafe fn to_napi_value(env: sys::napi_env, value: Self) -> Result<sys::napi_value> {
        let copy = BufferSlice::copy_from(&Env::from_raw(env), value)?;
        unsafe { ToNapiValue::to_napi_value(env, &copy) }
    }
}
