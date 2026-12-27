//! The locks of the standard library. Built with `--features lockcheck`, they also remember the order in which
//! threads take them, and stop the program as soon as two threads could ever wait for each other: a check
//! then finds a deadlock without having to meet it.
#[cfg(not(feature = "lockcheck"))]
pub use std::sync::{Mutex, MutexGuard, RwLock};
#[cfg(feature = "lockcheck")]
pub use checked::{Mutex, MutexGuard, RwLock};

#[cfg(feature = "lockcheck")]
mod checked {
    use std::backtrace::Backtrace;
    use std::cell::RefCell;
    use std::collections::{HashMap, HashSet};
    use std::ops::{Deref, DerefMut};
    use std::sync;

    thread_local!(static HELD: RefCell<Vec<usize>> = const { RefCell::new(vec![]) });
    /// Which lock was taken while which other one was held, and where that was first.
    static ORDER: sync::Mutex<Option<HashMap<usize, HashMap<usize, String>>>> = sync::Mutex::new(None);

    fn path(m: &HashMap<usize, HashMap<usize, String>>, at: usize, to: usize, seen: &mut HashSet<usize>) -> Option<String> {
        let next = m.get(&at)?;
        if let Some(x) = next.get(&to) {
            return Some(x.clone());
        }
        next.iter().filter(|x| seen.insert(*x.0)).collect::<Vec<_>>().into_iter().find_map(|(n, x)| path(m, *n, to, seen).map(|y| format!("{x}\n   and\n{y}")))
    }
    fn before(lock: usize, what: &str) {
        HELD.with_borrow_mut(|held| {
            if !held.is_empty() {
                let mut g = ORDER.lock().unwrap();
                let m = g.get_or_insert_default();
                for &h in held.iter() {
                    if h != lock && m.get(&h).is_some_and(|x| x.contains_key(&lock)) {
                        continue;
                    }
                    let here = format!("{what}\n{}", Backtrace::force_capture());
                    if let Some(there) = if h == lock { Some("it is held already".into()) } else { path(m, lock, h, &mut HashSet::new()) } {
                        eprintln!("LOCKS IN THE WRONG ORDER, here:\n{here}\n   the other way round:\n{there}");
                        std::process::abort();
                    }
                    m.entry(h).or_default().insert(lock, here);
                }
            }
            held.push(lock);
        });
    }
    fn after(lock: usize) {
        HELD.with_borrow_mut(|h| h.iter().rposition(|&x| x == lock).map(|i| h.remove(i)));
    }

    pub struct Guard<G>(G, usize);
    pub type MutexGuard<'a, T> = Guard<sync::MutexGuard<'a, T>>;
    impl<G> Drop for Guard<G> {
        fn drop(&mut self) {
            after(self.1);
        }
    }
    impl<G: Deref> Deref for Guard<G> {
        type Target = G::Target;
        fn deref(&self) -> &G::Target {
            &self.0
        }
    }
    impl<G: DerefMut> DerefMut for Guard<G> {
        fn deref_mut(&mut self) -> &mut G::Target {
            &mut self.0
        }
    }

    #[derive(Default)]
    pub struct Mutex<T>(sync::Mutex<T>);
    impl<T> Mutex<T> {
        pub const fn new(x: T) -> Self {
            Mutex(sync::Mutex::new(x))
        }
        pub fn get_mut(&mut self) -> Result<&mut T, ()> {
            Ok(self.0.get_mut().unwrap())
        }
        pub fn lock(&self) -> Result<MutexGuard<'_, T>, ()> {
            let at = &raw const *self as usize;
            before(at, std::any::type_name::<T>());
            Ok(Guard(self.0.lock().unwrap(), at))
        }
    }
    #[derive(Default)]
    pub struct RwLock<T>(sync::RwLock<T>);
    impl<T> RwLock<T> {
        pub const fn new(x: T) -> Self {
            RwLock(sync::RwLock::new(x))
        }
        pub fn read(&self) -> Result<Guard<sync::RwLockReadGuard<'_, T>>, ()> {
            let at = &raw const *self as usize;
            before(at, std::any::type_name::<T>());
            Ok(Guard(self.0.read().unwrap(), at))
        }
        pub fn write(&self) -> Result<Guard<sync::RwLockWriteGuard<'_, T>>, ()> {
            let at = &raw const *self as usize;
            before(at, std::any::type_name::<T>());
            Ok(Guard(self.0.write().unwrap(), at))
        }
    }
}
