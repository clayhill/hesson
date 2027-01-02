//! The side of `hsn profile` that is in the program.
//!
//! A thousand times a second, every thread gets a signal, and writes down which calls it is in.
//! The addresses go to a file at the end, and `hsn` finds out what they are. The program is
//! built with frame pointers, so following the calls is a matter of reading a linked list.
#[cfg(all(any(target_os = "macos", target_os = "linux"), target_pointer_width = "64", any(target_arch = "aarch64", target_arch = "x86_64")))]
mod on {
    use std::cell::Cell;
    use std::io::Write;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
    use std::sync::{Mutex, OnceLock, PoisonError};
    use std::time::Duration;

    const PAUSE: Duration = Duration::from_millis(1);
    /// Room for the samples, in words. It is only taken when it is used
    const ROOM: usize = 32 << 20;
    /// Calls per sample
    const DEPTH: usize = 400;

    static SAMPLES: OnceLock<Box<[AtomicUsize]>> = OnceLock::new();
    static USED: AtomicUsize = AtomicUsize::new(0);
    static ON: AtomicBool = AtomicBool::new(false);
    static STOP: AtomicBool = AtomicBool::new(false);
    static THREADS: Mutex<Vec<usize>> = Mutex::new(vec![]);

    thread_local! {
        /// The end of the stack
        static BASE: Cell<usize> = const { Cell::new(0) };
        /// The processor time of this thread at the last sample
        static LAST: Cell<u64> = const { Cell::new(0) };
        static GUARD: Cell<Option<Guard>> = const { Cell::new(None) };
    }

    #[cfg(target_os = "macos")]
    mod sys {
        #[repr(C)]
        pub struct Action {
            pub handler: usize,
            pub mask: u32,
            pub flags: i32,
        }
        pub const INFO_AND_RESTART: i32 = 0x42;
        pub const THREAD_TIME: i32 = 16;
        pub fn action(handler: usize) -> Action {
            Action { handler, mask: 0, flags: INFO_AND_RESTART }
        }
        extern "C" {
            fn pthread_get_stackaddr_np(thread: usize) -> usize;
        }
        /// The highest address of the stack
        pub unsafe fn top(me: usize) -> usize {
            pthread_get_stackaddr_np(me)
        }
        /// The address of the code and of the frame that the signal interrupted, and the register
        /// that has the way back to the caller, or on Intel where the stack ends
        pub unsafe fn place(context: *const u8) -> [usize; 3] {
            let m = *(context.add(48) as *const *const u8);
            #[cfg(target_arch = "aarch64")]
            let at = [16 + 32 * 8, 16 + 29 * 8, 16 + 30 * 8];
            #[cfg(target_arch = "x86_64")]
            let at = [16 + 16 * 8, 16 + 6 * 8, 16 + 7 * 8];
            at.map(|a| *(m.add(a) as *const usize))
        }
    }
    #[cfg(target_os = "linux")]
    mod sys {
        #[repr(C)]
        pub struct Action {
            pub handler: usize,
            pub mask: [u64; 16],
            pub flags: i32,
            pub restorer: usize,
        }
        pub const THREAD_TIME: i32 = 3;
        pub fn action(handler: usize) -> Action {
            Action { handler, mask: [0; 16], flags: 0x1000_0004, restorer: 0 }
        }
        extern "C" {
            fn pthread_getattr_np(thread: usize, attributes: *mut u64) -> i32;
            fn pthread_attr_getstack(attributes: *const u64, low: *mut usize, size: *mut usize) -> i32;
            fn pthread_attr_destroy(attributes: *mut u64) -> i32;
        }
        /// The highest address of the stack
        pub unsafe fn top(me: usize) -> usize {
            // More room than any C library needs
            let (mut attributes, mut low, mut size) = ([0u64; 16], 0, 0);
            if pthread_getattr_np(me, attributes.as_mut_ptr()) != 0 {
                return 0;
            }
            pthread_attr_getstack(attributes.as_ptr(), &mut low, &mut size);
            pthread_attr_destroy(attributes.as_mut_ptr());
            low + size
        }
        pub unsafe fn place(context: *const u8) -> [usize; 3] {
            #[cfg(target_arch = "aarch64")]
            let at = [176 + 8 + 32 * 8, 176 + 8 + 29 * 8, 176 + 8 + 30 * 8];
            #[cfg(target_arch = "x86_64")]
            let at = [40 + 16 * 8, 40 + 10 * 8, 40 + 15 * 8];
            at.map(|a| *(context.add(a) as *const usize))
        }
    }

    extern "C" {
        fn sigaction(signal: i32, new: *const sys::Action, old: *mut sys::Action) -> i32;
        fn pthread_self() -> usize;
        fn pthread_kill(thread: usize, signal: i32) -> i32;
        fn clock_gettime(clock: i32, time: *mut [i64; 2]) -> i32;
    }
    const SIGINT: i32 = 2;
    const SIGPROF: i32 = 27;

    fn time() -> u64 {
        let mut t = [0i64; 2];
        // SAFETY: on these systems a `timespec` is two numbers of 64 bits
        unsafe { clock_gettime(sys::THREAD_TIME, &mut t) };
        t[0] as u64 * 1_000_000_000 + t[1] as u64
    }

    /// Only reads memory of its own stack, and writes to what was made before.
    extern "C" fn sample(_: i32, _: *const u8, context: *const u8) {
        if !ON.load(Relaxed) {
            return;
        }
        let now = time();
        let spent = now.saturating_sub(LAST.with(|l| l.replace(now)));
        // It was waiting, and the signals are all that it did
        if spent < 50_000 {
            return;
        }
        let Some(room) = SAMPLES.get() else { return };
        let base = BASE.with(|b| b.get());
        let low = &now as *const u64 as usize;
        // SAFETY: the system made `context`. A frame is only read if it is in the part of the
        // stack that is in use, and each one is further up than the last
        unsafe {
            let [code, mut frame, back] = sys::place(context);
            let mut all = [0usize; DEPTH];
            all[0] = code;
            // A small function of the system, such as the one that copies memory, has no frame.
            // Then this is the only trace of what called it; `hsn` sees whether it is needed
            all[1] = if cfg!(target_arch = "aarch64") {
                back
            } else {
                let start = hesson_profile_start as *const () as usize;
                let words = (back..frame.min(base).min(back + 512)).step_by(8).filter(|a| a % 8 == 0 && *a > low);
                words.map(|a| *(a as *const usize)).find(|w| w.abs_diff(start) < 32 << 20).unwrap_or(0)
            };
            let (mut n, mut last) = (2, low);
            while n < DEPTH && frame > last && frame + 16 <= base && frame % 8 == 0 {
                let back = *(frame as *const usize).add(1);
                if back == 0 {
                    break;
                }
                all[n] = back;
                n += 1;
                last = frame;
                frame = *(frame as *const usize);
            }
            let at = USED.fetch_add(n + 2, Relaxed);
            if at + n + 2 > room.len() {
                ON.store(false, Relaxed);
                return;
            }
            room[at].store(spent as usize, Relaxed);
            room[at + 1].store(n, Relaxed);
            for i in 0..n {
                room[at + 2 + i].store(all[i], Relaxed);
            }
        }
    }

    extern "C" fn interrupt(_: i32, _: *const u8, _: *const u8) {
        STOP.store(true, Relaxed);
    }

    struct Guard(usize);
    impl Drop for Guard {
        fn drop(&mut self) {
            // After this nobody sends it a signal
            THREADS.lock().unwrap_or_else(PoisonError::into_inner).retain(|t| *t != self.0);
        }
    }

    /// At the start of each thread that runs code of the program.
    pub(crate) fn thread() {
        if SAMPLES.get().is_none() {
            return;
        }
        // SAFETY: these only ask about the thread that runs now
        let me = unsafe { pthread_self() };
        BASE.with(|b| b.set(unsafe { sys::top(me) }));
        LAST.with(|l| l.set(time()));
        GUARD.with(|g| g.set(Some(Guard(me))));
        THREADS.lock().unwrap_or_else(PoisonError::into_inner).push(me);
    }

    /// `hsn` compares where this is with where the file says it is.
    #[cfg_attr(not(feature = "ruby"), no_mangle)]
    #[inline(never)]
    pub extern "C" fn hesson_profile_start() {
        if std::env::var_os("HESSON_PROFILE").is_none() {
            return;
        }
        let room: Vec<usize> = vec![0; ROOM];
        // SAFETY: both are the same in memory
        let room = unsafe { Box::from_raw(Box::into_raw(room.into_boxed_slice()) as *mut [AtomicUsize]) };
        let _ = SAMPLES.set(room);
        // SAFETY: the handlers only do what is allowed in one
        unsafe {
            sigaction(SIGPROF, &sys::action(sample as *const () as usize), std::ptr::null_mut());
            sigaction(SIGINT, &sys::action(interrupt as *const () as usize), std::ptr::null_mut());
        }
        thread();
        ON.store(true, Relaxed);
        std::thread::spawn(|| loop {
            std::thread::sleep(PAUSE);
            if STOP.load(Relaxed) {
                finish();
                std::process::exit(130);
            }
            for t in THREADS.lock().unwrap_or_else(PoisonError::into_inner).iter() {
                // SAFETY: a thread is taken off the list before it ends
                unsafe { pthread_kill(*t, SIGPROF) };
            }
        });
    }

    /// Writes the samples to the file that `hsn` asked for.
    pub(crate) fn finish() {
        let Some(room) = SAMPLES.get() else { return };
        ON.store(false, Relaxed);
        // A handler that is busy has time to finish
        std::thread::sleep(PAUSE * 5);
        let Some(mut f) = std::env::var_os("HESSON_PROFILE").and_then(|p| std::fs::File::create(p).ok()) else { return };
        let mut out = vec![];
        let mut add = |n: usize| out.extend_from_slice(&(n as u64).to_le_bytes());
        add(hesson_profile_start as *const () as usize);
        let mut at = 0;
        while at + 2 <= room.len() {
            let (spent, n) = (room[at].load(Relaxed), room[at + 1].load(Relaxed));
            if n == 0 || at + 2 + n > room.len() {
                break;
            }
            add(spent);
            add(n);
            room[at + 2..at + 2 + n].iter().for_each(|a| add(a.load(Relaxed)));
            at += n + 2;
        }
        let _ = f.write_all(&out);
    }
}

#[cfg(not(all(any(target_os = "macos", target_os = "linux"), target_pointer_width = "64", any(target_arch = "aarch64", target_arch = "x86_64"))))]
mod on {
    pub(crate) fn thread() {}
    pub(crate) fn finish() {}
    pub fn hesson_profile_start() {}
}

pub use on::hesson_profile_start as start;
pub(crate) use on::{finish, thread};
