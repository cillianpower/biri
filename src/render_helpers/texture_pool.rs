//! Textures of windows that were opening, closing or resizing, kept a moment for the next ones.
//!
//! To free a texture of a window's size takes the driver a millisecond or two, and so does the first
//! draw into a new one: together about half a frame at 120 Hz, as each window opens and closes. But
//! those that come and go quickly tend to be of the same few sizes.

use std::cell::RefCell;
use std::ops::{Deref, DerefMut};
use std::time::{Duration, Instant};

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::gles::{GlesError, GlesRenderer, GlesTexture};
use smithay::backend::renderer::{ContextId, Offscreen as _, Renderer as _, Texture as _};
use smithay::utils::{Buffer, Size};

/// How long a texture waits for its next use.
const KEEP_FOR: Duration = Duration::from_secs(5);

/// How many bytes of them wait at most. A window over a whole 4K screen is 32 MiB.
const KEEP_AT_MOST: usize = 128 * 1024 * 1024;

/// Anything smaller than this many pixels is quick to make and to free.
const WORTH_IT: usize = 128 * 128;

const FOURCC: Fourcc = Fourcc::Abgr8888;

thread_local! {
    static WAITING: RefCell<Vec<Waiting>> = const { RefCell::new(Vec::new()) };
}

struct Waiting {
    texture: GlesTexture,
    context: ContextId<GlesTexture>,
    since: Instant,
}

/// A texture that waits for its next use once it's dropped.
#[derive(Debug)]
pub struct PooledTexture {
    texture: GlesTexture,
    context: ContextId<GlesTexture>,
}

impl PooledTexture {
    /// A texture of exactly this size. What is in it can be anything.
    pub fn new(renderer: &mut GlesRenderer, size: Size<i32, Buffer>) -> Result<Self, GlesError> {
        let context = renderer.context_id();

        let found = WAITING.with_borrow_mut(|waiting| {
            // The last one in is the likeliest to still be in the chip's caches.
            let idx = waiting.iter_mut().rposition(|w| {
                // Some frame may still hold on to it.
                w.context == context && w.texture.size() == size && w.texture.is_unique_reference()
            })?;
            Some(waiting.remove(idx).texture)
        });

        let texture = match found {
            Some(texture) => texture,
            None => {
                let _span = tracy_client::span!("PooledTexture::new, a new one");
                renderer.create_buffer(FOURCC, size)?
            }
        };

        Ok(Self { texture, context })
    }
}

impl Deref for PooledTexture {
    type Target = GlesTexture;

    fn deref(&self) -> &Self::Target {
        &self.texture
    }
}

impl DerefMut for PooledTexture {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.texture
    }
}

impl Drop for PooledTexture {
    fn drop(&mut self) {
        if pixels(&self.texture) < WORTH_IT {
            return;
        }

        // The thread may be ending.
        let _ = WAITING.try_with(|waiting| {
            let mut waiting = waiting.borrow_mut();
            waiting.push(Waiting {
                texture: self.texture.clone(),
                context: self.context.clone(),
                since: Instant::now(),
            });

            let mut bytes: usize = waiting.iter().map(|w| 4 * pixels(&w.texture)).sum();
            while bytes > KEEP_AT_MOST {
                bytes -= 4 * pixels(&waiting.remove(0).texture);
            }
        });
    }
}

fn pixels(texture: &GlesTexture) -> usize {
    let size = texture.size();
    size.w.max(0) as usize * size.h.max(0) as usize
}

/// Frees a texture that has waited for too long: one at a time, so that no frame has to pay for all.
pub fn free_old() {
    WAITING.with_borrow_mut(|waiting| {
        if waiting
            .first()
            .is_some_and(|w| w.since.elapsed() > KEEP_FOR)
        {
            waiting.remove(0);
        }
    });
}

/// Frees all that wait.
#[cfg(test)]
pub fn clear() {
    WAITING.with_borrow_mut(Vec::clear);
}

/// How many wait.
#[cfg(test)]
pub fn waiting() -> usize {
    WAITING.with_borrow(Vec::len)
}
