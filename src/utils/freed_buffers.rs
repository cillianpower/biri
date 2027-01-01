//! Lets go of clients' buffers on a thread of its own.
//!
//! Whoever closes the last handle to a buffer frees its memory, and for one of a window's size the
//! kernel takes a millisecond or two for that. A client closes its own first as a rule, so it was
//! left to the renderer, in the middle of a frame. With one more handle that is closed a little
//! later, the renderer's isn't the last.

use std::os::fd::OwnedFd;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use smithay::backend::allocator::dmabuf::{Dmabuf, WeakDmabuf};

/// The renderer closes its handle as it draws next, or once the chip is done with the last frame that
/// had the buffer in it.
const AFTER: Duration = Duration::from_millis(50);

#[derive(Debug, Default)]
pub struct FreedBuffers {
    /// Destroyed by their clients, but something here may still use them.
    destroyed: Vec<(WeakDmabuf, Vec<OwnedFd>)>,
    /// Nobody uses these any more, and the renderer finds out in this redraw.
    unused: Vec<Vec<OwnedFd>>,
    thread: Option<Sender<(Instant, Vec<OwnedFd>)>>,
}

impl FreedBuffers {
    /// A client has destroyed this buffer.
    pub fn destroyed(&mut self, dmabuf: &Dmabuf) {
        let handles = dmabuf.handles().map(|fd| fd.try_clone_to_owned());
        // Out of file descriptors, maybe. Then the renderer frees it.
        if let Ok(handles) = handles.collect() {
            self.destroyed.push((dmabuf.weak(), handles));
        }
    }

    pub fn before_redraw(&mut self) {
        let unused = self.destroyed.extract_if(.., |(buf, _)| buf.is_gone());
        self.unused.extend(unused.map(|(_, handles)| handles));
    }

    pub fn after_redraw(&mut self) {
        if self.unused.is_empty() {
            return;
        }

        let thread = self.thread.get_or_insert_with(|| {
            let (tx, rx) = mpsc::channel();
            let res = thread::Builder::new()
                .name("Freed Buffers".to_owned())
                .spawn(move || close_later(rx));
            if let Err(err) = res {
                warn!("error spawning a thread to free buffers: {err:?}");
            }
            tx
        });

        let at = Instant::now() + AFTER;
        for handles in self.unused.drain(..) {
            // Without the thread they are closed here.
            let _ = thread.send((at, handles));
        }
    }
}

fn close_later(rx: Receiver<(Instant, Vec<OwnedFd>)>) {
    while let Ok((at, handles)) = rx.recv() {
        thread::sleep(at.saturating_duration_since(Instant::now()));
        drop(handles);
    }
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::io::Read as _;

    use smithay::backend::allocator::dmabuf::DmabufFlags;
    use smithay::backend::allocator::{Fourcc, Modifier};

    use super::*;

    #[test]
    fn a_buffer_is_held_until_after_the_redraw_that_forgets_it() {
        // The other end of a pipe reads its end once the last handle is closed.
        let (mut ours, theirs) = std::io::pipe().unwrap();
        let mut builder = Dmabuf::builder(
            (64, 64),
            Fourcc::Argb8888,
            Modifier::Linear,
            DmabufFlags::empty(),
        );
        builder.add_plane(OwnedFd::from(theirs), 0, 256);
        let dmabuf = builder.build().unwrap();

        let mut freed = FreedBuffers::default();
        freed.destroyed(&dmabuf);
        // Still on the screen.
        freed.before_redraw();
        freed.after_redraw();
        assert_eq!(freed.destroyed.len(), 1);

        drop(dmabuf);
        freed.before_redraw();
        assert_eq!((freed.destroyed.len(), freed.unused.len()), (0, 1));
        let sent = Instant::now();
        freed.after_redraw();
        assert!(freed.unused.is_empty());

        assert_eq!(ours.read(&mut [0]).unwrap(), 0);
        assert!(sent.elapsed() >= AFTER);
    }

    #[test]
    fn what_is_left_is_closed_at_the_end() {
        let null = File::open("/dev/null").unwrap();
        let (tx, rx) = mpsc::channel();
        tx.send((Instant::now(), vec![null.into()])).unwrap();
        drop(tx);
        close_later(rx);
    }
}
