//! Single-owner native Luau frontend. Only owned Rust data leaves a query.
#![cfg(not(target_arch = "wasm32"))]

// Link the same Ast, Config, Compiler and VM archives as the engine.
extern crate mlua;

use std::{ffi::c_void, marker::PhantomData, ptr::NonNull, time::Duration};

#[repr(C)]
#[derive(Clone, Copy)]
struct Text<'a> {
    data: *const u8,
    len: usize,
    borrow: PhantomData<&'a str>,
}

impl<'a> From<&'a str> for Text<'a> {
    fn from(s: &'a str) -> Self {
        Self {
            data: s.as_ptr(),
            len: s.len(),
            borrow: PhantomData,
        }
    }
}

impl Text<'_> {
    unsafe fn copy(self) -> String {
        if self.len == 0 {
            return String::new();
        }
        String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(self.data, self.len) })
            .into_owned()
    }
}

#[repr(u32)]
pub enum DefinitionKind {
    Class,
    Property,
    Method,
    Global,
    Alias,
}

#[repr(C)]
pub struct Definition<'a> {
    name: Text<'a>,
    owner: Text<'a>,
    ty: Text<'a>,
    kind: DefinitionKind,
}

impl<'a> Definition<'a> {
    pub fn new(kind: DefinitionKind, name: &'a str, owner: &'a str, ty: &'a str) -> Self {
        Self {
            name: name.into(),
            owner: owner.into(),
            ty: ty.into(),
            kind,
        }
    }
}

#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Error,
    UnknownGlobal,
    Local,
    Field,
    Property,
    Function,
    Method,
    ClassMember,
    NoCheck,
}

#[repr(C)]
struct RawItem<'a> {
    name: Text<'a>,
    detail: Text<'a>,
    line: u32,
    column: u32,
    end_line: u32,
    end_column: u32,
    kind: Kind,
}

/// Positions are zero-based UTF-8 byte columns, like Luau's Location.
#[derive(Debug)]
pub struct Item {
    pub name: String,
    pub detail: String,
    pub start: (usize, usize),
    pub end: (usize, usize),
    pub kind: Kind,
}

extern "C" {
    fn rustudio_analysis_create(
        defs: *const Definition<'_>,
        count: usize,
        seconds: f64,
    ) -> *mut c_void;
    fn rustudio_analysis_destroy(editor: *mut c_void);
    fn rustudio_analysis_query(
        editor: *mut c_void,
        source: Text<'_>,
        complete: bool,
        line: u32,
        column: u32,
        out: *mut c_void,
        emit: unsafe extern "C" fn(*mut c_void, RawItem<'_>),
    ) -> bool;
}

unsafe extern "C" fn emit(out: *mut c_void, item: RawItem<'_>) {
    // The C++ caller lends both strings until this callback returns. The
    // stack-local vector is exclusively borrowed for the synchronous query.
    unsafe {
        (*out.cast::<Vec<Item>>()).push(Item {
            name: item.name.copy(),
            detail: item.detail.copy(),
            start: (item.line as usize, item.column as usize),
            end: (item.end_line as usize, item.end_column as usize),
            kind: item.kind,
        });
    }
}

pub struct Frontend(NonNull<c_void>);

impl Frontend {
    pub fn new(definitions: &[Definition<'_>], budget: Duration) -> Option<Self> {
        // The constructor copies definitions into the global arena.
        NonNull::new(unsafe {
            rustudio_analysis_create(
                definitions.as_ptr(),
                definitions.len(),
                budget.as_secs_f64(),
            )
        })
        .map(Self)
    }

    /// None requests diagnostics and hover types. A cursor requests completions.
    pub fn query(&mut self, source: &str, cursor: Option<usize>) -> Option<Vec<Item>> {
        let before = source.get(..cursor.unwrap_or(0))?;
        let line = before.bytes().filter(|&b| b == b'\n').count();
        let column = before.rsplit('\n').next()?.len();
        let mut items = Vec::new();
        // No pointer to Rust data is retained by the frontend after this call.
        let ok = unsafe {
            rustudio_analysis_query(
                self.0.as_ptr(),
                source.into(),
                cursor.is_some(),
                line.try_into().ok()?,
                column.try_into().ok()?,
                (&mut items as *mut Vec<Item>).cast(),
                emit,
            )
        };
        ok.then_some(items)
    }
}

impl Drop for Frontend {
    fn drop(&mut self) {
        unsafe { rustudio_analysis_destroy(self.0.as_ptr()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consecutive_queries_replace_the_module_and_reuse_builtins() {
        let mut frontend = Frontend::new(&[], Duration::from_secs(1)).unwrap();
        let src = "--!strict\nlocal x: number = 'oops'\nprint(x)";
        let result = frontend.query(src, None).unwrap();
        assert!(
            result
                .iter()
                .any(|v| v.kind == Kind::Error && v.detail.contains("number")),
            "{result:?}"
        );
        let src = "local value = {hello = 1}\nvalue.";
        let results = frontend.query(src, Some(src.len())).unwrap();
        assert!(results.iter().any(|v| v.name == "hello"), "{results:?}");
        assert!(frontend
            .query("print(math.abs(1))", None)
            .unwrap()
            .iter()
            .all(|i| i.kind != Kind::Error));
        assert!(frontend.query("é", Some(1)).is_none());
    }
}
