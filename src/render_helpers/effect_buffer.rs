use anyhow::{ensure, Context as _};
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::element::utils::RescaleRenderElement;
use smithay::backend::renderer::element::{Id, RenderElementStates};
use smithay::backend::renderer::gles::{GlesFrame, GlesRenderer, GlesTexture};
use smithay::backend::renderer::utils::{CommitCounter, DamageBag};
use smithay::backend::renderer::{
    Bind as _, Color32F, ContextId, FrameContext as _, Offscreen as _, Renderer as _, Texture,
};
use smithay::utils::{Buffer, Logical, Physical, Point, Rectangle, Scale, Size, Transform};

use crate::niri::OutputRenderElements;
use crate::render_helpers::blur::{Blur, BlurOptions};

#[derive(Debug)]
pub struct EffectBuffer {
    /// Size of the effect buffer.
    size: Size<i32, Buffer>,
    /// Scale of the effect buffer.
    scale: Scale<f64>,
    /// Options for blurring.
    blur_options: BlurOptions,

    /// Elements to be rendered on demand.
    elements: Elements,
    /// The elements rendered as they are, for those who don't blur them.
    sharp: Contents,
    /// The elements rendered at a half of the size, to be blurred.
    ///
    /// The first step of the blur halves them anyway and the last one brings them back, and those two
    /// are most of its work: each is as many pixels as all the steps between them several times over.
    half: Contents,
    /// Blurred version of `half`.
    ///
    /// When it needs to be blurred again, this field must be reset to `None`.
    blurred: Option<GlesTexture>,
    /// Which commit of `half` was blurred last.
    blurred_commit: Option<CommitCounter>,
    /// Blurring program, if available.
    blur: Option<Blur>,
}

#[derive(Debug, Default)]
struct Elements {
    // Kept when cleared to avoid reallocating it every time.
    list: Vec<OutputRenderElements<GlesRenderer>>,
    /// Which contents these are: goes up each time there are new ones, 0 is none so far.
    generation: u64,
    /// Whether the list has been cleared since: it is not that there is nothing to render, there is
    /// just nothing to render it from.
    cleared: bool,
    /// Whether there was something in the list when it was cleared.
    cleared_some: bool,
}

/// The elements rendered at one size.
#[derive(Debug)]
struct Contents {
    /// Id of the elements that show this version.
    id: Id,
    offscreen: Option<Offscreen>,
    /// Generation of the elements it was last asked for.
    generation: u64,
    /// Where the texture changed, in its own pixels, with a commit counter that takes into account
    /// how it is blurred too.
    damage: DamageBag<i32, Buffer>,
}

#[derive(Debug)]
struct Offscreen {
    /// The texture with the offscreen contents.
    texture: GlesTexture,
    /// Id of the renderer context that the texture comes from.
    renderer_context_id: ContextId<GlesTexture>,
    /// Scale of the elements.
    scale: Scale<f64>,
    /// Damage tracker for drawing to the texture.
    damage: OutputDamageTracker,
    /// Render element states from the last render into the offscreen.
    states: RenderElementStates,
}

/// After how many new contents that it wasn't asked for, and the other version was, an offscreen is
/// let go of.
const UNUSED_GENERATIONS: u64 = 120;

impl EffectBuffer {
    pub fn new() -> Self {
        Self {
            size: Size::default(),
            scale: Scale::from(1.),
            blur_options: BlurOptions::default(),
            elements: Elements::default(),
            sharp: Contents::new(),
            half: Contents::new(),
            blurred: None,
            blurred_commit: None,
            blur: None,
        }
    }

    /// Id of the element that shows it, blurred or not: each has its own, as their commits aren't the
    /// same either.
    pub fn id(&self, blur: bool) -> &Id {
        if blur {
            &self.half.id
        } else {
            &self.sharp.id
        }
    }

    pub fn commit(&self, blur: bool) -> CommitCounter {
        self.contents(blur).damage.current_commit()
    }

    fn contents(&self, blur: bool) -> &Contents {
        if blur {
            &self.half
        } else {
            &self.sharp
        }
    }

    /// Where the texture that `render` gives changed since `commit`, in pixels of the full size.
    /// `None` if that isn't known: then it is all of it.
    pub fn damage_since(
        &self,
        blur: bool,
        commit: Option<CommitCounter>,
    ) -> Option<Vec<Rectangle<f64, Buffer>>> {
        let damage = self.contents(blur).damage.damage_since(commit)?;
        // What changed shows as far as the blur reaches, and is sampled linearly after that.
        let reach = if blur {
            self.half_blur_options().reach() + 1
        } else {
            0
        };
        let scale = self.texture_scale(blur);
        let damage = damage.into_iter().map(|mut rect| {
            rect.loc -= Point::from((reach, reach));
            rect.size += Size::from((2 * reach, 2 * reach));
            rect.to_f64().downscale(scale)
        });
        Some(damage.collect())
    }

    pub fn logical_size(&self) -> Size<f64, Logical> {
        self.size.to_f64().to_logical(self.scale, Transform::Normal)
    }

    pub fn scale(&self) -> Scale<f64> {
        self.scale
    }

    /// Each version of the contents that is in use: the id of its elements, and the render element
    /// states of what is in it.
    pub fn in_use(&self) -> impl Iterator<Item = (&Id, &RenderElementStates)> {
        [&self.sharp, &self.half]
            .into_iter()
            .filter(|contents| contents.generation == self.elements.generation)
            .filter_map(|contents| Some((&contents.id, &contents.offscreen.as_ref()?.states)))
    }

    /// Size of the texture that `render` gives.
    ///
    /// Rounded up, so that there is always something of it.
    fn texture_size(&self, blur: bool) -> Size<i32, Buffer> {
        if blur && self.blurs_half() {
            Size::from(((self.size.w + 1) / 2, (self.size.h + 1) / 2))
        } else {
            self.size
        }
    }

    /// How many pixels of the texture that `render` gives one pixel of the contents is.
    pub fn texture_scale(&self, blur: bool) -> Scale<f64> {
        let size = self.texture_size(blur).to_f64();
        let full = self.size.to_f64();
        Scale {
            x: size.w / f64::max(full.w, 1.),
            y: size.h / f64::max(full.h, 1.),
        }
    }

    /// Whether it is blurred from half the size. A blur of a single pass has no steps to spare.
    fn blurs_half(&self) -> bool {
        self.blur_options.passes > 1
    }

    pub fn update_size(&mut self, size: Size<i32, Physical>, scale: Scale<f64>) {
        self.size = size.to_logical(1).to_buffer(1, Transform::Normal);
        self.scale = scale;
    }

    pub fn update_blur_options(&mut self, options: BlurOptions) {
        if self.blur_options == options {
            return;
        }

        // The offscreen notices by itself if this makes it another size.
        self.blur_options = options;

        // Also when there is nothing blurred right now: it can be dropped already because something changed, with only that
        // part of the half size known to be due.
        self.blurred = None;
        self.half.damage.reset();
    }

    /// Storage for new contents.
    pub fn elements(&mut self) -> &mut Vec<OutputRenderElements<GlesRenderer>> {
        self.elements.generation += 1;
        self.elements.cleared = false;
        self.elements.list.clear();

        // Against each other: when nobody asks for either, they are out of sight and not out of use, like
        // those of a workspace that isn't on screen.
        let newest = u64::max(self.sharp.generation, self.half.generation);
        for contents in [&mut self.sharp, &mut self.half] {
            if newest - contents.generation > UNUSED_GENERATIONS
                && contents.offscreen.take().is_some()
            {
                trace!("dropping an offscreen that nobody asks for");
            }
        }
        if self.half.offscreen.is_none() {
            self.blurred = None;
            self.blur = None;
        }

        &mut self.elements.list
    }

    /// Drops the elements, which keep other things alive. What was rendered of them stays.
    pub fn clear_elements(&mut self) {
        if !self.elements.cleared {
            self.elements.cleared_some = !self.elements.list.is_empty();
        }
        self.elements.list.clear();
        self.elements.cleared = true;
    }

    /// Whether nothing is in it: then there is nothing to see of it either.
    pub fn is_empty(&self) -> bool {
        self.elements.list.is_empty() && !(self.elements.cleared && self.elements.cleared_some)
    }

    pub fn prepare(&mut self, renderer: &mut GlesRenderer, blur: bool) -> bool {
        let size = self.texture_size(blur);
        let texture_scale = self.texture_scale(blur);
        let contents = if blur {
            &mut self.half
        } else {
            &mut self.sharp
        };

        match contents.prepare(renderer, size, self.scale, texture_scale, &self.elements) {
            Ok(true) => {
                if blur {
                    self.blurred = None;
                }
            }
            Ok(false) => (),
            Err(err) => {
                warn!("error preparing offscreen: {err:?}");
                return false;
            }
        }

        if blur {
            match self.prepare_blur(renderer) {
                Ok(true) => (),
                // Nobody is to count on it: it can't be drawn.
                Ok(false) => return false,
                Err(err) => {
                    warn!("error preparing blur: {err:?}");
                    return false;
                }
            }
        }

        true
    }

    /// The options for blurring the half-size contents, so that they look as the full-size ones
    /// blurred with the options that were set.
    fn half_blur_options(&self) -> BlurOptions {
        if self.blurs_half() {
            self.blur_options.from_half()
        } else {
            self.blur_options
        }
    }

    /// Returns whether it can be blurred.
    fn prepare_blur(&mut self, renderer: &mut GlesRenderer) -> anyhow::Result<bool> {
        if self.blurred.is_some() {
            // Already rendered.
            return Ok(true);
        }

        let options = self.half_blur_options();
        let offscreen = self.half.offscreen.as_ref().context("missing offscreen")?;

        if let Some(blur) = &self.blur {
            if blur.context_id() != renderer.context_id() {
                debug!("recreating blur: renderer changed");
                self.blur = None;
            }
        }

        let blur = if let Some(blur) = &mut self.blur {
            blur
        } else {
            let Some(blur) = Blur::new(renderer) else {
                // Missing blur shader.
                return Ok(false);
            };
            self.blur.insert(blur)
        };

        ensure!(
            offscreen.renderer_context_id == renderer.context_id(),
            "wrong renderer context id"
        );

        blur.prepare_textures(
            |fourcc, size| renderer.create_buffer(fourcc, size),
            &offscreen.texture,
            options,
        )
        .context("error preparing blur textures")?;

        Ok(true)
    }

    pub fn render(&mut self, frame: &mut GlesFrame, blur: bool) -> anyhow::Result<GlesTexture> {
        if !blur {
            let offscreen = self.sharp.offscreen.as_ref();
            return Ok(offscreen.context("offscreen is missing")?.texture.clone());
        }

        if let Some(texture) = &self.blurred {
            return Ok(texture.clone());
        }

        let options = self.half_blur_options();
        let offscreen = self.half.offscreen.as_ref();
        let offscreen = offscreen.context("offscreen is missing")?;
        let blur = self.blur.as_mut().context("blur is missing")?;
        let mut guard = frame.renderer();
        let renderer = guard.as_mut();
        let changed = self.half.damage.damage_since(self.blurred_commit);
        let changed = changed.map(|rects| {
            let rects = rects.iter().copied();
            rects.reduce(Rectangle::merge).unwrap_or_default()
        });
        let blurred = blur
            .render(renderer, &offscreen.texture, options, changed)
            .context("error rendering blur")?;
        self.blurred_commit = Some(self.half.damage.current_commit());
        Ok(self.blurred.insert(blurred).clone())
    }
}

impl Contents {
    fn new() -> Self {
        Self {
            id: Id::new(),
            offscreen: None,
            generation: 0,
            damage: DamageBag::default(),
        }
    }

    /// Renders the elements at `texture_scale` of their size into a texture of `size`, if they are
    /// new, and returns whether that changed anything.
    fn prepare(
        &mut self,
        renderer: &mut GlesRenderer,
        size: Size<i32, Buffer>,
        scale: Scale<f64>,
        texture_scale: Scale<f64>,
        elements: &Elements,
    ) -> anyhow::Result<bool> {
        let _span = tracy_client::span!("Contents::prepare");

        // Check if we need to create or recreate the texture.
        let size_string;
        let mut reason = "";
        if let Some(Offscreen {
            texture,
            renderer_context_id,
            ..
        }) = &mut self.offscreen
        {
            let old_size = texture.size();
            if old_size != size {
                size_string = format!(
                    "size changed from {} × {} to {} × {}",
                    old_size.w, old_size.h, size.w, size.h
                );
                reason = &size_string;

                self.offscreen = None;
            } else if !texture.is_unique_reference() {
                reason = "not unique";

                self.offscreen = None;
            } else if *renderer_context_id != renderer.context_id() {
                reason = "renderer id changed";

                self.offscreen = None;
            }
        } else {
            reason = "first render";
        }

        // Where it changed, `None` for all of it.
        let mut changed = Some(Vec::new());
        let buffer_size = size.to_logical(1, Transform::Normal).to_physical(1);

        let offscreen = if let Some(offscreen) = &mut self.offscreen {
            offscreen
        } else {
            trace!("creating new offscreen texture: {reason}");
            let span = tracy_client::span!("creating effect offscreen texture");
            span.emit_text(reason);

            let texture: GlesTexture = renderer
                .create_buffer(Fourcc::Abgr8888, size)
                .context("error creating texture")?;

            // Nothing is in it yet, also if these elements were asked for before.
            self.generation = 0;
            changed = None;

            self.offscreen.insert(Offscreen {
                texture,
                renderer_context_id: renderer.context_id(),
                scale,
                damage: OutputDamageTracker::new(buffer_size, scale, Transform::Normal),
                states: RenderElementStates::default(),
            })
        };

        // Recreate the damage tracker if the scale changes. We already recreate it for buffer size
        // changes, and transform is always Normal.
        if offscreen.scale != scale {
            offscreen.scale = scale;

            trace!("recreating damage tracker due to scale change");
            offscreen.damage = OutputDamageTracker::new(buffer_size, scale, Transform::Normal);
            changed = None;
        }

        // Render the elements if any.
        //
        // If they have been cleared, what is there stays; but if there is nothing yet, it has to be
        // nothing and not whatever was in that memory.
        if self.generation == 0 || (self.generation != elements.generation && !elements.cleared) {
            let elements_at_scale: Vec<_> = elements
                .list
                .iter()
                .map(|elem| {
                    RescaleRenderElement::from_element(elem, Point::default(), texture_scale)
                })
                .collect();

            let mut target = renderer
                .bind(&mut offscreen.texture)
                .context("error binding texture")?;
            let res = offscreen
                .damage
                .render_output(
                    renderer,
                    &mut target,
                    1,
                    &elements_at_scale,
                    Color32F::TRANSPARENT,
                )
                .context("error rendering")?;

            if let (Some(changed), Some(damage)) = (&mut changed, res.damage) {
                let to_buffer = |rect: &Rectangle<i32, Physical>| {
                    rect.to_logical(1).to_buffer(
                        1,
                        Transform::Normal,
                        &size.to_logical(1, Transform::Normal),
                    )
                };
                changed.extend(damage.iter().map(to_buffer));
            }
            offscreen.states = res.states;
            self.generation = elements.generation;
        }

        match changed {
            Some(rects) if rects.is_empty() => return Ok(false),
            Some(rects) => self.damage.add(rects),
            None => self.damage.reset(),
        }
        Ok(true)
    }
}
