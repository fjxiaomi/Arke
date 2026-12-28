// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! 按需加载系统 SQLite，只读查询 SVN 工作副本数据库。

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::Path;
use std::sync::OnceLock;

/// 不透明的数据库和查询句柄。
type Raw = *mut c_void;

const OK: c_int = 0;
const ROW: c_int = 100;
const DONE: c_int = 101;
const NULL: c_int = 5;
const OPEN_READONLY: c_int = 0x1;
#[cfg(test)]
const OPEN_TO_MAKE: c_int = 0x2 | 0x4;
/// 要求 SQLite 复制绑定内容。
const COPIED: isize = -1;
/// 等待其他进程释放锁的时间上限。
const BUSY_MS: c_int = 2000;

/// Windows 系统库加载器。
#[cfg(windows)]
mod library {
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };
    use windows::core::{PCSTR, w};

    pub(super) struct Library(HMODULE);

    impl Library {
        pub(super) fn load() -> Option<Self> {
            // SAFETY: 仅从系统目录加载，模块在进程内常驻，函数指针始终有效。
            unsafe { LoadLibraryExW(w!("winsqlite3.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }
                .ok()
                .map(Self)
        }

        /// 解析函数地址。
        pub(super) fn find(&self, name: &std::ffi::CStr) -> Option<*const ()> {
            // SAFETY: 名称以零结尾且模块已加载。
            let found = unsafe { GetProcAddress(self.0, PCSTR(name.as_ptr().cast())) }?;
            Some(found as *const ())
        }
    }
}

/// Unix 系统库加载器。
#[cfg(unix)]
mod library {
    use std::ffi::c_void;

    pub(super) struct Library(*mut c_void);

    impl Library {
        pub(super) fn load() -> Option<Self> {
            // SAFETY: 按版本加载系统库并在进程内常驻。
            let library = unsafe { libc::dlopen(c"libsqlite3.so.0".as_ptr(), libc::RTLD_NOW) };
            (!library.is_null()).then_some(Self(library))
        }

        /// 解析函数地址。
        pub(super) fn find(&self, name: &std::ffi::CStr) -> Option<*const ()> {
            // SAFETY: 名称以零结尾且库已加载。
            let found = unsafe { libc::dlsym(self.0, name.as_ptr()) };
            (!found.is_null()).then_some(found.cast_const().cast())
        }
    }
}

/// A browser has no SQLite.
#[cfg(not(any(windows, unix)))]
mod library {
    pub(super) struct Library;

    impl Library {
        pub(super) fn load() -> Option<Self> {
            None
        }

        pub(super) fn find(&self, _name: &std::ffi::CStr) -> Option<*const ()> {
            None
        }
    }
}

macro_rules! api {
    ($($field:ident: fn($($arg:ty),*) -> $ret:ty = $symbol:literal;)*) => {
        /// SQLite 稳定 C 接口的函数指针。
        struct Api {
            $($field: unsafe extern "C" fn($($arg),*) -> $ret,)*
        }

        impl Api {
            fn load() -> Option<Self> {
                let library = library::Library::load()?;
                Some(Self {
                    $($field: {
                        let found = library.find($symbol)?;
                        // SAFETY: 函数声明与对应的 SQLite 接口签名一致。
                        unsafe {
                            std::mem::transmute::<
                                *const (),
                                unsafe extern "C" fn($($arg),*) -> $ret,
                            >(found)
                        }
                    },)*
                })
            }
        }
    };
}

api! {
    open: fn(*const c_char, *mut Raw, c_int, *const c_char) -> c_int = c"sqlite3_open_v2";
    close: fn(Raw) -> c_int = c"sqlite3_close_v2";
    busy_timeout: fn(Raw, c_int) -> c_int = c"sqlite3_busy_timeout";
    prepare: fn(Raw, *const c_char, c_int, *mut Raw, *mut *const c_char) -> c_int
        = c"sqlite3_prepare_v2";
    finalize: fn(Raw) -> c_int = c"sqlite3_finalize";
    bind_text: fn(Raw, c_int, *const c_char, c_int, isize) -> c_int = c"sqlite3_bind_text";
    step: fn(Raw) -> c_int = c"sqlite3_step";
    column_type: fn(Raw, c_int) -> c_int = c"sqlite3_column_type";
    column_int64: fn(Raw, c_int) -> i64 = c"sqlite3_column_int64";
    column_blob: fn(Raw, c_int) -> *const c_void = c"sqlite3_column_blob";
    column_bytes: fn(Raw, c_int) -> c_int = c"sqlite3_column_bytes";
}

/// 缓存一次加载结果，系统缺少 SQLite 时返回空。
fn api() -> Option<&'static Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    API.get_or_init(Api::load).as_ref()
}

/// 打开的数据库连接。
pub(super) struct Database {
    api: &'static Api,
    raw: Raw,
}

impl Drop for Database {
    fn drop(&mut self) {
        // SAFETY: 连接只关闭一次，查询的借用不会超过连接生命周期。
        unsafe { (self.api.close)(self.raw) };
    }
}

/// 当前结果行仅在下一次步进前有效。
pub(super) struct Row<'q> {
    api: &'static Api,
    query: Raw,
    /// 行所属的查询。
    of: std::marker::PhantomData<&'q ()>,
}

impl Row<'_> {
    /// 区分整数列与空值。
    pub(super) fn number(&self, column: c_int) -> Option<i64> {
        // SAFETY: 查询当前停在有效行，超出列范围时按空值处理。
        let kind = unsafe { (self.api.column_type)(self.query, column) };
        if kind == NULL {
            return None;
        }
        // SAFETY: 已确认当前列非空。
        Some(unsafe { (self.api.column_int64)(self.query, column) })
    }

    /// 读取非空列的原始字节。
    pub(super) fn bytes(&self, column: c_int) -> Option<&[u8]> {
        // SAFETY: 查询停在有效行，缺失列按空值处理。
        let kind = unsafe { (self.api.column_type)(self.query, column) };
        if kind == NULL {
            return None;
        }
        // SAFETY: 先获取内容指针再读取其对应长度。
        let start = unsafe { (self.api.column_blob)(self.query, column) };
        // SAFETY: 查询仍停在同一行。
        let len = unsafe { (self.api.column_bytes)(self.query, column) };
        // 空字符串可能没有地址。
        if start.is_null() {
            return Some(&[]);
        }
        // SAFETY: 当前借用保证查询不会步进，指针在这段时间内有效。
        Some(unsafe { std::slice::from_raw_parts(start.cast(), usize::try_from(len).ok()?) })
    }

    /// 只接受有效的 UTF-8 文本。
    pub(super) fn text(&self, column: c_int) -> Option<&str> {
        std::str::from_utf8(self.bytes(column)?).ok()
    }
}

impl Database {
    /// 以只读方式打开工作副本数据库。
    pub(super) fn open(path: &Path) -> Option<Self> {
        Self::with(path, OPEN_READONLY)
    }

    /// 仅测试可创建数据库。
    #[cfg(test)]
    pub(super) fn create(path: &Path) -> Option<Self> {
        Self::with(path, OPEN_TO_MAKE)
    }

    fn with(path: &Path, how: c_int) -> Option<Self> {
        let api = api()?;
        // 所有平台都使用 UTF-8 路径。
        let name = CString::new(path.to_str()?).ok()?;
        let mut raw = std::ptr::null_mut();
        // SAFETY: 路径以零结尾，输出地址有效。
        let opened = unsafe { (api.open)(name.as_ptr(), &raw mut raw, how, std::ptr::null()) };
        // 打开失败的句柄也需要关闭。
        let database = Self { api, raw };
        if opened != OK {
            return None;
        }
        // SAFETY: 数据库已打开。
        unsafe { (api.busy_timeout)(raw, BUSY_MS) };
        Some(database)
    }

    /// 按位置绑定参数，逐行处理查询结果。
    pub(super) fn rows(
        &self,
        query: &CStr,
        words: &[&str],
        mut each: impl FnMut(&Row<'_>) -> Option<()>,
    ) -> Option<()> {
        /// 所有退出路径都释放查询。
        struct Query(&'static Api, Raw);
        impl Drop for Query {
            fn drop(&mut self) {
                // SAFETY: 已准备的语句仅释放一次，空指针也可接受。
                unsafe { (self.0.finalize)(self.1) };
            }
        }
        let api = self.api;
        let mut raw = std::ptr::null_mut();
        // SAFETY: 连接已打开，语句以零结尾且输出指针有效。
        let prepared = unsafe {
            (api.prepare)(
                self.raw,
                query.as_ptr(),
                -1,
                &raw mut raw,
                std::ptr::null_mut(),
            )
        };
        let query = Query(api, raw);
        if prepared != OK {
            return None;
        }
        for (at, word) in (1..).zip(words) {
            let len = c_int::try_from(word.len()).ok()?;
            // SAFETY: 语句已准备好，绑定时复制指定长度的字节。
            let bound = unsafe { (api.bind_text)(query.1, at, word.as_ptr().cast(), len, COPIED) };
            if bound != OK {
                return None;
            }
        }
        loop {
            // SAFETY: 上一行的借用结束后才继续步进。
            match unsafe { (api.step)(query.1) } {
                ROW => each(&Row {
                    api,
                    query: query.1,
                    of: std::marker::PhantomData,
                })?,
                DONE => return Some(()),
                _ => return None,
            }
        }
    }
}
