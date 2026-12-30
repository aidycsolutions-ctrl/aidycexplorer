//! Tamaño de carpetas calculado en un hilo aparte.
//!
//! Recorrer una carpeta grande puede tardar segundos en un disco lento, así que la
//! ventana nunca lo hace: se lo pide a `FolderSizer` y recibe un aviso (desde el
//! hilo de trabajo) cuando cada tamaño está listo.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

use crate::fs::FolderSize;

#[derive(Default)]
struct State {
    queue: Vec<PathBuf>,
    bulk: HashSet<PathBuf>,
    focus: Option<PathBuf>,
    running: Option<PathBuf>,
    closed: bool,
    cache: HashMap<PathBuf, FolderSize>,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    abort: AtomicBool,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    /// El hilo está con `path` y no se le ha pedido abandonarla.
    fn is_running(&self, state: &State, path: &Path) -> bool {
        state.running.as_deref() == Some(path) && !self.abort.load(Ordering::Relaxed)
    }
}

pub struct FolderSizer(Arc<Shared>);

impl FolderSizer {
    pub fn new(
        compute: impl Fn(&Path, &AtomicBool) -> FolderSize + Send + 'static,
        notify: impl Fn(PathBuf) + Send + 'static,
    ) -> Self {
        let shared = Arc::new(Shared::default());
        let worker = shared.clone();
        std::thread::spawn(move || loop {
            let path = {
                let mut state = worker
                    .wake
                    .wait_while(worker.lock(), |state| {
                        state.queue.is_empty() && !state.closed
                    })
                    .unwrap();
                if state.closed {
                    return;
                }
                let path = state.queue.remove(0);
                state.running = Some(path.clone());
                worker.abort.store(false, Ordering::Relaxed);
                path
            };
            let result = compute(&path, &worker.abort);
            let mut state = worker.lock();
            state.running = None;
            if !worker.abort.load(Ordering::Relaxed) {
                state.bulk.remove(&path);
                state.cache.insert(path.clone(), result);
                drop(state);
                notify(path);
            }
        });
        Self(shared)
    }

    pub fn get(&self, path: &Path) -> Option<FolderSize> {
        self.0.lock().cache.get(path).copied()
    }

    pub fn is_pending(&self, path: &Path) -> bool {
        let state = self.0.lock();
        self.0.is_running(&state, path) || state.queue.iter().any(|queued| queued == path)
    }

    /// La carpeta que mira el usuario se adelanta a la cola y abandona la anterior.
    pub fn focus(&self, path: Option<&Path>) {
        let mut state = self.0.lock();
        let old = std::mem::replace(&mut state.focus, path.map(Path::to_path_buf));
        if let Some(old) =
            old.filter(|old| Some(old.as_path()) != path && !state.bulk.contains(old))
        {
            state.queue.retain(|queued| *queued != old);
            if state.running.as_ref() == Some(&old) {
                self.0.abort.store(true, Ordering::Relaxed);
            }
        }
        let Some(path) = path else { return };
        if state.cache.contains_key(path) || self.0.is_running(&state, path) {
            return;
        }
        state.queue.retain(|queued| queued != path);
        state.queue.insert(0, path.to_path_buf());
        self.0.wake.notify_one();
    }

    /// Pone en cola las carpetas sin medir y devuelve las que añadió.
    pub fn queue_all(&self, paths: Vec<PathBuf>) -> Vec<PathBuf> {
        let mut state = self.0.lock();
        let mut added = Vec::new();
        for path in paths {
            if state.cache.contains_key(&path) {
                continue;
            }
            state.bulk.insert(path.clone());
            if !self.0.is_running(&state, &path) && !state.queue.contains(&path) {
                state.queue.push(path.clone());
                added.push(path);
            }
        }
        self.0.wake.notify_one();
        added
    }

    /// El usuario se fue a otra carpeta: se descarta todo lo pendiente.
    pub fn reset(&self) {
        let mut state = self.0.lock();
        state.queue.clear();
        state.bulk.clear();
        state.focus = None;
        self.0.abort.store(true, Ordering::Relaxed);
    }

    /// Cambiaron archivos: lo medido puede no valer.
    pub fn forget(&self) {
        self.0.lock().cache.clear();
    }

    pub fn close(&self) {
        self.reset();
        self.0.lock().closed = true;
        self.0.wake.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn returning_to_an_abandoned_folder_measures_it_again() {
        let (started, starts) = mpsc::channel();
        let (done, results) = mpsc::channel();
        let (release, gate) = mpsc::channel::<()>();
        let sizer = FolderSizer::new(
            move |path, _| {
                started.send(path.to_path_buf()).unwrap();
                gate.recv().unwrap();
                FolderSize {
                    size: 7,
                    files: 1,
                    complete: true,
                }
            },
            move |path| done.send(path).unwrap(),
        );
        let (a, b) = (Path::new("/a"), Path::new("/b"));
        let wait = Duration::from_secs(5);
        sizer.focus(Some(a));
        assert_eq!(starts.recv_timeout(wait).unwrap(), a);
        sizer.focus(Some(b));
        sizer.focus(Some(a)); // «a» sigue corriendo, pero ya abandonada
        assert!(sizer.is_pending(a));
        for _ in 0..2 {
            release.send(()).unwrap();
        }
        assert_eq!(results.recv_timeout(wait).unwrap(), a);
        assert_eq!(sizer.get(a).unwrap().size, 7);
        assert!(sizer.get(b).is_none());
        sizer.close();
    }
}
