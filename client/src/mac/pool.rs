//! An autorelease pool around every call into Swift. What Foundation autoreleases there goes when
//! the pool around it ends, and a Rust thread has none: until the thread ends, that is, and
//! `host-discovery` never does (issue #32: 4 KB for every discovery request).

use std::ffi::c_void;
use std::marker::PhantomData;

extern "C" {
    /// libobjc.
    fn objc_autoreleasePoolPush() -> *mut c_void;
    fn objc_autoreleasePoolPop(pool: *mut c_void);
}

/// Ends on the thread it began on (not Send).
pub(super) struct Pool(*mut c_void, PhantomData<*mut ()>);

impl Pool {
    pub(super) fn new() -> Pool {
        Pool(unsafe { objc_autoreleasePoolPush() }, PhantomData)
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        unsafe { objc_autoreleasePoolPop(self.0) }
    }
}

/// Declares Swift functions (`@_cdecl`) like an `extern "C"` block does, each called in a pool of its
/// own. What they return must not be autoreleased (strings are malloc'd, see `take`).
macro_rules! swift {
    ($($(#[$m:meta])* fn $name:ident($($arg:ident: $ty:ty),* $(,)?) $(-> $ret:ty)?;)*) => {$(
        $(#[$m])*
        #[allow(clippy::too_many_arguments)]
        unsafe fn $name($($arg: $ty),*) $(-> $ret)? {
            extern "C" {
                fn $name($($arg: $ty),*) $(-> $ret)?;
            }
            let _pool = $crate::mac::pool::Pool::new();
            $name($($arg),*)
        }
    )*};
}
pub(super) use swift;

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::{c_char, CStr};
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

    static FREED: AtomicUsize = AtomicUsize::new(0);

    extern "C" {
        fn objc_getClass(name: *const c_char) -> *mut c_void;
        fn objc_allocateClassPair(superclass: *mut c_void, name: *const c_char, extra: usize) -> *mut c_void;
        fn objc_registerClassPair(class: *mut c_void);
        fn class_addMethod(class: *mut c_void, sel: *mut c_void, imp: extern "C" fn(*mut c_void, *mut c_void), types: *const c_char) -> bool;
        fn sel_registerName(name: *const c_char) -> *mut c_void;
        fn class_createInstance(class: *mut c_void, extra: usize) -> *mut c_void;
        fn objc_autorelease(obj: *mut c_void) -> *mut c_void;
    }

    extern "C" fn dealloc(_: *mut c_void, _: *mut c_void) {
        FREED.fetch_add(1, SeqCst);
    }

    /// On a thread that goes on, like `host-discovery`.
    #[test]
    fn autoreleased_objects_go_with_the_pool() {
        let s = |s: &'static CStr| s.as_ptr();
        std::thread::spawn(move || unsafe {
            let class = objc_allocateClassPair(objc_getClass(s(c"NSObject")), s(c"UulanPoolTest"), 0);
            assert!(!class.is_null());
            assert!(class_addMethod(class, sel_registerName(s(c"dealloc")), dealloc, s(c"v@:")));
            objc_registerClassPair(class);
            for n in 1..=100 {
                let pool = Pool::new();
                objc_autorelease(class_createInstance(class, 0));
                assert_eq!(FREED.load(SeqCst), n - 1);
                drop(pool);
                assert_eq!(FREED.load(SeqCst), n);
            }
        })
        .join()
        .unwrap();
    }
}
