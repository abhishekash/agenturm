//! Test-only exact SQLite page-cache acquisition cap for D08R candidate proof.
//! Copied from the D13 integration test support module so candidate proof runs
//! in an isolated lib-test child before SQLite initializes.
//!
//! Installs a counting wrapper around SQLite's default `pcache2` implementation
//! before SQLite initializes. The wrapper rejects every page fetch beyond the
//! configured budget, so the pager can never acquire more pages than the cap.
//! This is deliberately a dedicated test-process module: SQLite's page-cache
//! implementation is process-global configuration and is configured before the
//! first connection opens.

#![allow(dead_code)]
#![allow(unsafe_code)]

use rusqlite::ffi;
use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

static DEFAULT_METHODS: OnceLock<usize> = OnceLock::new();
static CAP: AtomicU64 = AtomicU64::new(u64::MAX);
static ATTEMPTS: AtomicU64 = AtomicU64::new(0);
static GRANTED: AtomicU64 = AtomicU64::new(0);
static ATTACHED_PAGE_GRANTS: AtomicU64 = AtomicU64::new(0);
static ATTACHED_LOOKUP_GRANTS: AtomicU64 = AtomicU64::new(0);
static DETACHED_GRANTS: AtomicU64 = AtomicU64::new(0);
static DENIED: AtomicU64 = AtomicU64::new(0);
static CACHES_CREATED: AtomicU64 = AtomicU64::new(0);
static CACHES_DESTROYED: AtomicU64 = AtomicU64::new(0);
static EPOCH: AtomicU64 = AtomicU64::new(0);
static INSTALLED: OnceLock<()> = OnceLock::new();

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CapSnapshot {
    pub cap: u64,
    pub attempts: u64,
    pub granted: u64,
    pub attached_page_grants: u64,
    pub attached_lookup_grants: u64,
    pub detached_grants: u64,
    pub denied: u64,
    pub caches_created: u64,
    pub caches_destroyed: u64,
}

struct WrappedPcache {
    inner: *mut ffi::sqlite3_pcache,
    created_epoch: u64,
}

fn default_methods() -> &'static ffi::sqlite3_pcache_methods2 {
    let pointer = *DEFAULT_METHODS.get().expect("default pcache recorded");
    // SAFETY: the leaked default methods live for the process lifetime.
    unsafe { &*(pointer as *const ffi::sqlite3_pcache_methods2) }
}

unsafe extern "C" fn wrapper_init(_arg: *mut c_void) -> i32 {
    // SAFETY: forwarding to SQLite's default pcache initializer before use.
    unsafe {
        let init = default_methods().xInit.expect("default pcache xInit");
        init(default_methods().pArg)
    }
}

unsafe extern "C" fn wrapper_shutdown(_arg: *mut c_void) {
    // SAFETY: forwarding to SQLite's default pcache shutdown.
    unsafe {
        if let Some(shutdown) = default_methods().xShutdown {
            shutdown(default_methods().pArg);
        }
    }
}

unsafe extern "C" fn wrapper_create(
    size_page: i32,
    size_extra: i32,
    purgeable: i32,
) -> *mut ffi::sqlite3_pcache {
    // SAFETY: forwarding creation to the configured default pcache.
    let inner = unsafe {
        let create = default_methods().xCreate.expect("default pcache xCreate");
        create(size_page, size_extra, purgeable)
    };
    if inner.is_null() {
        return std::ptr::null_mut();
    }
    CACHES_CREATED.fetch_add(1, Ordering::SeqCst);
    Box::into_raw(Box::new(WrappedPcache {
        inner,
        created_epoch: EPOCH.load(Ordering::SeqCst),
    }))
    .cast::<ffi::sqlite3_pcache>()
}

unsafe fn unwrap_pcache<'a>(cache: *mut ffi::sqlite3_pcache) -> &'a mut WrappedPcache {
    // SAFETY: every cache pointer handed to SQLite here was allocated by
    // wrapper_create and remains alive until wrapper_destroy.
    unsafe { &mut *cache.cast::<WrappedPcache>() }
}

unsafe extern "C" fn wrapper_cachesize(cache: *mut ffi::sqlite3_pcache, count: i32) {
    // SAFETY: cache is a wrapper allocated by wrapper_create.
    unsafe {
        let wrapped = unwrap_pcache(cache);
        let cachesize = default_methods().xCachesize.expect("default xCachesize");
        cachesize(wrapped.inner, count);
    }
}

unsafe extern "C" fn wrapper_pagecount(cache: *mut ffi::sqlite3_pcache) -> i32 {
    // SAFETY: cache is a wrapper allocated by wrapper_create.
    unsafe {
        let wrapped = unwrap_pcache(cache);
        let pagecount = default_methods().xPagecount.expect("default xPagecount");
        pagecount(wrapped.inner)
    }
}

unsafe extern "C" fn wrapper_fetch(
    cache: *mut ffi::sqlite3_pcache,
    key: u32,
    create_flag: i32,
) -> *mut ffi::sqlite3_pcache_page {
    let attempt = ATTEMPTS.fetch_add(1, Ordering::SeqCst).saturating_add(1);
    if attempt > CAP.load(Ordering::SeqCst) {
        DENIED.fetch_add(1, Ordering::SeqCst);
        return std::ptr::null_mut();
    }
    // SAFETY: cache is a wrapper allocated by wrapper_create.
    let wrapped = unsafe { unwrap_pcache(cache) };
    let detached = wrapped.created_epoch == EPOCH.load(Ordering::SeqCst);
    // SAFETY: forwarding the fetch to the configured default pcache.
    let page = unsafe {
        let fetch = default_methods().xFetch.expect("default xFetch");
        fetch(wrapped.inner, key, create_flag)
    };
    if !page.is_null() {
        GRANTED.fetch_add(1, Ordering::SeqCst);
        if detached {
            DETACHED_GRANTS.fetch_add(1, Ordering::SeqCst);
        } else if create_flag == 0 {
            ATTACHED_LOOKUP_GRANTS.fetch_add(1, Ordering::SeqCst);
        } else {
            ATTACHED_PAGE_GRANTS.fetch_add(1, Ordering::SeqCst);
        }
    }
    page
}

unsafe extern "C" fn wrapper_unpin(
    cache: *mut ffi::sqlite3_pcache,
    page: *mut ffi::sqlite3_pcache_page,
    discard: i32,
) {
    // SAFETY: cache and page came from the wrapped default pcache.
    unsafe {
        let wrapped = unwrap_pcache(cache);
        let unpin = default_methods().xUnpin.expect("default xUnpin");
        unpin(wrapped.inner, page, discard);
    }
}

unsafe extern "C" fn wrapper_rekey(
    cache: *mut ffi::sqlite3_pcache,
    page: *mut ffi::sqlite3_pcache_page,
    old_key: u32,
    new_key: u32,
) {
    // SAFETY: cache and page came from the wrapped default pcache.
    unsafe {
        let wrapped = unwrap_pcache(cache);
        let rekey = default_methods().xRekey.expect("default xRekey");
        rekey(wrapped.inner, page, old_key, new_key);
    }
}

unsafe extern "C" fn wrapper_truncate(cache: *mut ffi::sqlite3_pcache, limit: u32) {
    // SAFETY: cache is a wrapper allocated by wrapper_create.
    unsafe {
        let wrapped = unwrap_pcache(cache);
        let truncate = default_methods().xTruncate.expect("default xTruncate");
        truncate(wrapped.inner, limit);
    }
}

unsafe extern "C" fn wrapper_destroy(cache: *mut ffi::sqlite3_pcache) {
    // SAFETY: cache was allocated by wrapper_create; ownership ends here.
    unsafe {
        CACHES_DESTROYED.fetch_add(1, Ordering::SeqCst);
        let wrapped = Box::from_raw(cache.cast::<WrappedPcache>());
        let destroy = default_methods().xDestroy.expect("default xDestroy");
        destroy(wrapped.inner);
    }
}

unsafe extern "C" fn wrapper_shrink(cache: *mut ffi::sqlite3_pcache) {
    // SAFETY: cache is a wrapper allocated by wrapper_create.
    unsafe {
        let wrapped = unwrap_pcache(cache);
        let shrink = default_methods().xShrink.expect("default xShrink");
        shrink(wrapped.inner);
    }
}

/// Installs the counting pcache wrapper. Must be called before any SQLite
/// connection is opened in this process.
pub fn install() {
    INSTALLED.get_or_init(|| {
        let mut defaults: ffi::sqlite3_pcache_methods2 = unsafe { std::mem::zeroed() };
        // SAFETY: sqlite3_config GETPCACHE2 is called before initialization.
        let rc =
            unsafe { ffi::sqlite3_config(ffi::SQLITE_CONFIG_GETPCACHE2, &mut defaults as *mut _) };
        assert_eq!(rc, ffi::SQLITE_OK, "read default SQLite pcache methods");
        let leaked = Box::leak(Box::new(defaults));
        let _ = DEFAULT_METHODS.set(leaked as *const _ as usize);
        let methods = ffi::sqlite3_pcache_methods2 {
            iVersion: 1,
            pArg: std::ptr::null_mut(),
            xInit: Some(wrapper_init),
            xShutdown: Some(wrapper_shutdown),
            xCreate: Some(wrapper_create),
            xCachesize: Some(wrapper_cachesize),
            xPagecount: Some(wrapper_pagecount),
            xFetch: Some(wrapper_fetch),
            xUnpin: Some(wrapper_unpin),
            xRekey: Some(wrapper_rekey),
            xTruncate: Some(wrapper_truncate),
            xDestroy: Some(wrapper_destroy),
            xShrink: Some(wrapper_shrink),
        };
        // SAFETY: installing the wrapper before SQLite initializes.
        let rc = unsafe { ffi::sqlite3_config(ffi::SQLITE_CONFIG_PCACHE2, &methods as *const _) };
        assert_eq!(rc, ffi::SQLITE_OK, "install counting SQLite pcache");
    });
}

/// Resets the acquisition ledger and sets the hard cap for the next proof
/// window. A cap of `u64::MAX` disables rejection.
pub fn reset(cap: u64) {
    CAP.store(cap, Ordering::SeqCst);
    ATTEMPTS.store(0, Ordering::SeqCst);
    GRANTED.store(0, Ordering::SeqCst);
    ATTACHED_PAGE_GRANTS.store(0, Ordering::SeqCst);
    ATTACHED_LOOKUP_GRANTS.store(0, Ordering::SeqCst);
    DETACHED_GRANTS.store(0, Ordering::SeqCst);
    DENIED.store(0, Ordering::SeqCst);
    CACHES_CREATED.store(0, Ordering::SeqCst);
    CACHES_DESTROYED.store(0, Ordering::SeqCst);
    EPOCH.fetch_add(1, Ordering::SeqCst);
}

pub fn snapshot() -> CapSnapshot {
    CapSnapshot {
        cap: CAP.load(Ordering::SeqCst),
        attempts: ATTEMPTS.load(Ordering::SeqCst),
        granted: GRANTED.load(Ordering::SeqCst),
        attached_page_grants: ATTACHED_PAGE_GRANTS.load(Ordering::SeqCst),
        attached_lookup_grants: ATTACHED_LOOKUP_GRANTS.load(Ordering::SeqCst),
        detached_grants: DETACHED_GRANTS.load(Ordering::SeqCst),
        denied: DENIED.load(Ordering::SeqCst),
        caches_created: CACHES_CREATED.load(Ordering::SeqCst),
        caches_destroyed: CACHES_DESTROYED.load(Ordering::SeqCst),
    }
}
