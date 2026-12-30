use core::fmt;
use mpv_client_sys::{mpv_byte_array, mpv_node, mpv_node__bindgen_ty_1, mpv_node_list};
use std::{
    collections::HashMap,
    ffi::{CStr, CString, c_char, c_void},
    fmt::Display,
    hash::{BuildHasher, RandomState},
    ptr, slice,
};

use crate::{Handle, format::Format};

#[derive(Debug, Clone, Default)]
pub enum Node<S = RandomState> {
    #[default]
    None,
    String(String),
    Int(i64),
    Double(f64),
    Bool(bool),
    Bytes(Vec<u8>),
    Array(Vec<Self>),
    Map(HashMap<String, Self, S>),
}

impl Node<RandomState> {
    pub fn string(s: impl Into<String>) -> Self {
        Self::String(s.into())
    }

    #[must_use]
    pub const fn int(i: i64) -> Self {
        Self::Int(i)
    }

    #[must_use]
    pub const fn double(d: f64) -> Self {
        Self::Double(d)
    }

    #[must_use]
    pub const fn bool(b: bool) -> Self {
        Self::Bool(b)
    }

    pub fn bytes(ba: impl Into<Vec<u8>>) -> Self {
        Self::Bytes(ba.into())
    }

    pub fn array(a: impl Into<Vec<Self>>) -> Self {
        Self::Array(a.into())
    }

    pub fn map(m: impl Into<HashMap<String, Self>>) -> Self {
        Self::Map(m.into())
    }
}

impl Display for Node {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fn fmt_join<T, F>(f: &mut fmt::Formatter<'_>, iter: impl IntoIterator<Item = T>, mut format: F) -> fmt::Result
        where
            F: FnMut(T, &mut fmt::Formatter<'_>) -> fmt::Result,
        {
            let mut iter = iter.into_iter();
            if let Some(first) = iter.next() {
                format(first, f)?;
                for item in iter {
                    f.write_str(", ")?;
                    format(item, f)?;
                }
            }
            Ok(())
        }

        match self {
            Self::None => f.write_str("None"),
            Self::String(v) => write!(f, "\"{v}\""),
            Self::Int(v) => write!(f, "{v}"),
            Self::Double(v) => write!(f, "{v}"),
            Self::Bool(v) => write!(f, "{v}"),
            Self::Bytes(bytes) => {
                f.write_str("[")?;
                fmt_join(f, bytes, |b, f| write!(f, "{b}"))?;
                f.write_str("]")
            }
            Self::Array(nodes) => {
                f.write_str("[")?;
                fmt_join(f, nodes, |n, f| write!(f, "{n}"))?;
                f.write_str("]")
            }
            Self::Map(hash_map) => {
                f.write_str("{")?;
                fmt_join(f, hash_map, |(k, v), f| write!(f, "\"{k}\": {v}"))?;
                f.write_str("}")
            }
        }
    }
}

impl<'a, S: BuildHasher + Default> From<MpvNodeRef<'a>> for Node<S> {
    fn from(borrowed: MpvNodeRef<'a>) -> Self {
        borrowed.to_node()
    }
}

/// Borrowed view of an [`mpv_node`].
///
/// Does not own the node or its contents and never frees anything.
/// Creating one is `unsafe`; reading it afterwards is safe.
#[repr(transparent)]
#[derive(Clone, Copy)]
pub struct MpvNodeRef<'a>(&'a mpv_node);

impl<'a> MpvNodeRef<'a> {
    /// # Safety
    /// The union field selected by `node.format`, and everything reachable
    /// from it, must be valid for `'a`.
    pub const unsafe fn new(node: &'a mpv_node) -> Self {
        Self(node)
    }

    /// Returns `None` if `ptr` is null.
    ///
    /// # Safety
    /// A non-null `ptr` must point to an `mpv_node` that meets the requirements
    /// of [`new`](Self::new) and stays unchanged for `'a`.
    pub const unsafe fn from_ptr(ptr: *const c_void) -> Option<Self> {
        // SAFETY: guaranteed by the caller.
        match unsafe { ptr.cast::<mpv_node>().as_ref() } {
            Some(node) => Some(Self(node)),
            None => None,
        }
    }

    #[must_use]
    pub const fn format(self) -> Format {
        Format::from_u32(self.0.format)
    }

    pub fn to_node<S: BuildHasher + Default>(self) -> Node<S> {
        match self.format() {
            Format::String => {
                let string = unsafe { self.0.u.string };
                if string.is_null() {
                    Node::None
                } else {
                    Node::String(unsafe { CStr::from_ptr(string) }.to_string_lossy().into_owned())
                }
            }
            Format::Int => Node::Int(unsafe { self.0.u.int64 }),
            Format::Double => Node::Double(unsafe { self.0.u.double_ }),
            Format::Bool => Node::Bool(unsafe { self.0.u.flag } != 0),
            Format::Array => {
                let list = unsafe { self.0.u.list };
                if list.is_null() {
                    return Node::Array(Vec::default());
                }

                let list = unsafe { &*list };
                let len: usize = list.num.try_into().expect("num fits in usize");

                let values = list.values;
                let values = if len == 0 || values.is_null() {
                    &[]
                } else {
                    unsafe { slice::from_raw_parts(values, len) }
                };

                Node::Array(values.iter().map(|raw_node| MpvNodeRef(raw_node).to_node()).collect())
            }
            Format::Map => {
                let list = unsafe { self.0.u.list };
                if list.is_null() {
                    return Node::Map(HashMap::default());
                }

                let list = unsafe { &*self.0.u.list };
                let len: usize = list.num.try_into().expect("num fits in usize");

                let values = list.values;
                let values = if len == 0 || values.is_null() {
                    &[]
                } else {
                    unsafe { slice::from_raw_parts(values, len) }
                };

                let keys = list.keys;
                let keys = if len == 0 || keys.is_null() {
                    &[]
                } else {
                    unsafe { slice::from_raw_parts(keys, len) }
                };

                let map = keys
                    .iter()
                    .zip(values.iter())
                    .filter_map(|(&k, v)| {
                        if k.is_null() {
                            None
                        } else {
                            let key = unsafe { CStr::from_ptr(k) }.to_string_lossy().into_owned();
                            let node = MpvNodeRef(v).to_node();
                            Some((key, node))
                        }
                    })
                    .collect();

                Node::Map(map)
            }
            Format::Bytes => {
                let ba = unsafe { self.0.u.ba };
                if ba.is_null() {
                    return Node::Bytes(Vec::default());
                }

                let ba = unsafe { &*self.0.u.ba };
                let size = ba.size;

                let data = ba.data;
                let data = if size == 0 || data.is_null() {
                    &[]
                } else {
                    unsafe { slice::from_raw_parts(data.cast(), size) }
                };

                Node::Bytes(data.to_vec())
            }
            _ => Node::None,
        }
    }
}

/// An [`mpv_node`] whose contents are allocated by libmpv.
///
/// Used as an output argument (e.g. [`mpv_client_sys::mpv_get_property`], [`mpv_client_sys::mpv_command_ret`]).
/// The contents are released with [`free_node_contents()`](Handle::free_node_contents()) on drop.
#[repr(transparent)]
pub struct NodeFromMpv(mpv_node);

impl NodeFromMpv {
    pub const fn as_mut_ptr(&mut self) -> *mut mpv_node {
        &raw mut self.0
    }

    pub const fn as_ref(&self) -> MpvNodeRef<'_> {
        MpvNodeRef(&self.0)
    }
}

impl Default for NodeFromMpv {
    fn default() -> Self {
        Self(mpv_node {
            format: Format::None.as_u32(),
            u: mpv_node__bindgen_ty_1 { int64: 0 },
        })
    }
}

impl Drop for NodeFromMpv {
    fn drop(&mut self) {
        Handle::free_node_contents(&raw mut self.0);
    }
}

/// An [`mpv_node`] whose contents are allocated by Rust.
///
/// Used as an input argument only: libmpv must not modify it,
/// because the contents are released by Rust's allocator on drop.
#[repr(transparent)]
pub struct NodeForMpv(mpv_node);

impl NodeForMpv {
    pub const fn as_mut_ptr(&mut self) -> *mut mpv_node {
        &raw mut self.0
    }

    /// # Errors
    /// If a string or a map key contains an interior NUL byte.
    pub fn from_node<S: BuildHasher + Default>(node: Node<S>) -> crate::Result<Self> {
        let mut mpv_node = mpv_node {
            format: 0,
            u: mpv_node__bindgen_ty_1 { int64: 0 },
        };

        match node {
            Node::None => {
                mpv_node.format = Format::None.as_u32();
            }
            Node::String(string) => {
                mpv_node.format = Format::String.as_u32();
                mpv_node.u.string = CString::new(string)?.into_raw();
            }
            Node::Int(int64) => {
                mpv_node.format = Format::Int.as_u32();
                mpv_node.u.int64 = int64;
            }
            Node::Double(float64) => {
                mpv_node.format = Format::Double.as_u32();
                mpv_node.u.double_ = float64;
            }
            Node::Bool(bool) => {
                mpv_node.format = Format::Bool.as_u32();
                mpv_node.u.flag = i32::from(bool);
            }
            Node::Array(node_array) => {
                mpv_node.format = Format::Array.as_u32();
                mpv_node.u.list = MpvNodeListOwned::from_array(node_array)?;
            }
            Node::Map(node_map) => {
                mpv_node.format = Format::Map.as_u32();
                mpv_node.u.list = MpvNodeListOwned::from_map(node_map)?;
            }
            Node::Bytes(byte_array) => {
                mpv_node.format = Format::Bytes.as_u32();
                mpv_node.u.ba = MpvNodeByteArrayOwned::from_byte_array(byte_array);
            }
        }

        Ok(Self(mpv_node))
    }
}

impl Default for NodeForMpv {
    fn default() -> Self {
        Self(mpv_node {
            format: Format::None.as_u32(),
            u: mpv_node__bindgen_ty_1 { int64: 0 },
        })
    }
}

impl<S: BuildHasher + Default> TryFrom<Node<S>> for NodeForMpv {
    type Error = crate::Error;

    fn try_from(node: Node<S>) -> crate::Result<Self> {
        Self::from_node(node)
    }
}

impl Drop for NodeForMpv {
    fn drop(&mut self) {
        unsafe {
            match Format::from_u32(self.0.format) {
                Format::String => {
                    let string_ptr = self.0.u.string;
                    if !string_ptr.is_null() {
                        drop(CString::from_raw(string_ptr));
                    }
                }
                Format::Array | Format::Map => {
                    let list_ptr = self.0.u.list;
                    if !list_ptr.is_null() {
                        drop(MpvNodeListOwned::from_raw(list_ptr));
                    }
                }
                Format::Bytes => {
                    let ba_ptr = self.0.u.ba;
                    if !ba_ptr.is_null() {
                        drop(MpvNodeByteArrayOwned::from_raw(ba_ptr));
                    }
                }
                _ => {}
            }
        }
    }
}

#[repr(transparent)]
struct MpvNodeListOwned(*mut mpv_node_list);

impl MpvNodeListOwned {
    const unsafe fn from_raw(ptr: *mut mpv_node_list) -> Self {
        Self(ptr)
    }

    fn from_array<S: BuildHasher + Default>(node_array: Vec<Node<S>>) -> crate::Result<*mut mpv_node_list> {
        let len = node_array.len().min(i32::MAX as usize);
        let keys = ptr::null_mut();
        if len == 0 {
            return Ok(Box::into_raw(Box::new(mpv_node_list {
                num: 0,
                values: ptr::null_mut(),
                keys,
            })));
        }

        let values = node_array
            .into_iter()
            .take(len)
            .map(NodeForMpv::from_node)
            .collect::<crate::Result<Vec<_>>>()?;
        let values = Box::into_raw(values.into_boxed_slice()).cast();

        let num = i32::try_from(len).unwrap_or(i32::MAX);
        Ok(Box::into_raw(Box::new(mpv_node_list { num, keys, values })))
    }

    fn from_map<S: BuildHasher + Default>(node_map: HashMap<String, Node<S>, S>) -> crate::Result<*mut mpv_node_list> {
        let len = node_map.len().min(i32::MAX as usize);
        if len == 0 {
            return Ok(Box::into_raw(Box::new(mpv_node_list {
                num: 0,
                values: ptr::null_mut(),
                keys: ptr::null_mut(),
            })));
        }

        // Keys stay owned `CString`s until every entry is converted, so an error leaks nothing.
        let entries = node_map
            .into_iter()
            .take(len)
            .map(|(key, node)| Ok((CString::new(key)?, NodeForMpv::from_node(node)?)))
            .collect::<crate::Result<Vec<_>>>()?;

        let (keys, values): (Vec<*mut c_char>, Vec<NodeForMpv>) =
            entries.into_iter().map(|(key, node)| (key.into_raw(), node)).unzip();

        let (keys, values) = (
            Box::into_raw(keys.into_boxed_slice()).cast(),
            Box::into_raw(values.into_boxed_slice()).cast(),
        );

        let num = i32::try_from(len).unwrap_or(i32::MAX);
        Ok(Box::into_raw(Box::new(mpv_node_list { num, keys, values })))
    }
}

impl Drop for MpvNodeListOwned {
    fn drop(&mut self) {
        if self.0.is_null() {
            return;
        }

        let list = unsafe { Box::from_raw(self.0) };
        let len = usize::try_from(list.num).unwrap_or(0);

        if !list.keys.is_null() {
            let keys_ptr = ptr::slice_from_raw_parts_mut(list.keys.cast::<*mut c_char>(), len);
            let keys = unsafe { Box::from_raw(keys_ptr) };
            for &key in &keys {
                if !key.is_null() {
                    drop(unsafe { CString::from_raw(key) });
                }
            }
        }

        if !list.values.is_null() {
            let values_ptr = ptr::slice_from_raw_parts_mut(list.values.cast::<NodeForMpv>(), len);
            drop(unsafe { Box::from_raw(values_ptr) });
        }
    }
}

struct MpvNodeByteArrayOwned(*mut mpv_byte_array);

impl MpvNodeByteArrayOwned {
    const unsafe fn from_raw(ptr: *mut mpv_byte_array) -> Self {
        Self(ptr)
    }

    fn from_byte_array(byte_array: Vec<u8>) -> *mut mpv_byte_array {
        let size = byte_array.len();
        let data = if byte_array.is_empty() {
            ptr::null_mut()
        } else {
            Box::into_raw(byte_array.into_boxed_slice()).cast()
        };

        Box::into_raw(Box::new(mpv_byte_array { data, size }))
    }
}

impl Drop for MpvNodeByteArrayOwned {
    fn drop(&mut self) {
        if self.0.is_null() {
            return;
        }

        let ba = unsafe { Box::from_raw(self.0) };
        if !ba.data.is_null() {
            let data_ptr = ptr::slice_from_raw_parts_mut(ba.data.cast::<u8>(), ba.size);
            drop(unsafe { Box::from_raw(data_ptr) });
        }
    }
}
