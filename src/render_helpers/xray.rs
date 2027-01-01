use std::array;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use glam::{Mat3, Vec2};
use niri_config::CornerRadius;
use smithay::backend::renderer::element::{Element, Id, RenderElement};
use smithay::backend::renderer::gles::{
    ffi, GlesError, GlesFrame, GlesRenderer, GlesTexProgram, GlesTexture, Uniform,
};
use smithay::backend::renderer::utils::{CommitCounter, DamageSet, OpaqueRegions};
use smithay::backend::renderer::Color32F;
use smithay::utils::user_data::UserDataMap;
use smithay::utils::{Buffer, Logical, Physical, Point, Rectangle, Scale, Size, Transform};

use crate::backend::tty::{TtyFrame, TtyRenderer, TtyRendererError};
use crate::layer::BackdropPictures;
use crate::render_helpers::background_effect::{AlphaMask, RenderParams, ALPHA_MASK_UNIT};
use crate::render_helpers::effect_buffer::EffectBuffer;
use crate::render_helpers::renderer::AsGlesFrame as _;
use crate::render_helpers::shaders::{mat3_uniform, Shaders};
use crate::render_helpers::{aux_texture, RenderCtx, RenderTarget};
use crate::utils::region::TransformedRegion;

/// One effect buffer per render target, to avoid constant rerendering when screencasting.
pub type TargetBuffers = [Rc<RefCell<EffectBuffer>>; RenderTarget::COUNT];

#[derive(Debug)]
pub struct Xray {
    pub buffers: XrayBuffers,
    pub backdrop_color: Color32F,
    /// Geometry, background color and id of the visible workspaces.
    pub workspaces: Vec<(Rectangle<f64, Logical>, Color32F, u64)>,
    /// Whose picture is in the backdrop.
    pub pictures: BackdropPictures,
}

#[derive(Debug, Clone)]
pub struct XrayBuffers {
    /// Background layers that every workspace shows.
    pub background: TargetBuffers,
    /// Background of the workspaces that have a background layer of their own, by workspace id.
    pub own_background: HashMap<u64, TargetBuffers>,
    pub backdrop: TargetBuffers,
    /// The backdrop as it is with one workspace's own layer in it, by workspace id.
    pub own_backdrop: HashMap<u64, TargetBuffers>,
}

impl XrayBuffers {
    fn new_target_buffers() -> TargetBuffers {
        array::from_fn(|_| Rc::new(RefCell::new(EffectBuffer::new())))
    }

    /// Keeps own background buffers for exactly these workspaces.
    pub fn set_own_backgrounds(&mut self, ids: &[u64]) {
        Self::set_own(&mut self.own_background, ids);
    }

    /// Keeps own backdrop buffers for exactly these workspaces.
    pub fn set_own_backdrops(&mut self, ids: &[u64]) {
        Self::set_own(&mut self.own_backdrop, ids);
    }

    fn set_own(own: &mut HashMap<u64, TargetBuffers>, ids: &[u64]) {
        own.retain(|id, _| ids.contains(id));
        for id in ids {
            own.entry(*id).or_insert_with(Self::new_target_buffers);
        }
    }

    pub fn background_for(&self, workspace_id: u64) -> &TargetBuffers {
        self.own_background
            .get(&workspace_id)
            .unwrap_or(&self.background)
    }

    fn backdrop_for(&self, workspace_id: Option<u64>) -> &TargetBuffers {
        workspace_id
            .and_then(|id| self.own_backdrop.get(&id))
            .unwrap_or(&self.backdrop)
    }

    /// All buffers, with the workspace that they are for, and whether they are of the backdrop.
    pub fn with_workspaces(&self) -> impl Iterator<Item = (Option<u64>, bool, &TargetBuffers)> {
        let own_background = self.own_background.iter();
        let own_backdrop = self.own_backdrop.iter();
        [
            (None, false, &self.background),
            (None, true, &self.backdrop),
        ]
        .into_iter()
        .chain(own_background.map(|(id, buffers)| (Some(*id), false, buffers)))
        .chain(own_backdrop.map(|(id, buffers)| (Some(*id), true, buffers)))
    }

    fn all(&self) -> impl Iterator<Item = &TargetBuffers> {
        self.with_workspaces().map(|(_, _, buffers)| buffers)
    }

    /// All buffers for all render targets.
    pub fn iter(&self) -> impl Iterator<Item = &Rc<RefCell<EffectBuffer>>> {
        self.all().flatten()
    }

    /// All buffers for one render target.
    pub fn for_target(
        &self,
        target: RenderTarget,
    ) -> impl Iterator<Item = &Rc<RefCell<EffectBuffer>>> {
        self.all().map(move |buffers| &buffers[target as usize])
    }

    /// Makes one render target use the buffers of another.
    pub fn alias_target(&mut self, target: RenderTarget, source: RenderTarget) {
        for buffers in [&mut self.background, &mut self.backdrop]
            .into_iter()
            .chain(self.own_background.values_mut())
            .chain(self.own_backdrop.values_mut())
        {
            buffers[target as usize] = Rc::clone(&buffers[source as usize]);
        }
    }
}

/// Position for drawing xray background.
#[derive(Debug, Clone, Copy)]
pub struct XrayPos {
    /// Position of geometry relative to the backdrop in zoomed coordinates.
    ///
    /// Should be upscaled by `zoom` to get position in backdrop coordinates.
    pub pos_in_backdrop: Point<f64, Logical>,

    /// Zoom factor between backdrop coordinates and geometry.
    pub zoom: f64,
}

impl XrayPos {
    pub fn new(pos_in_backdrop: Point<f64, Logical>, zoom: f64) -> Self {
        Self {
            pos_in_backdrop: pos_in_backdrop.downscale(zoom),
            zoom,
        }
    }

    pub fn offset(mut self, offset: Point<f64, Logical>) -> Self {
        self.pos_in_backdrop += offset;
        self
    }
}

impl Default for XrayPos {
    fn default() -> Self {
        Self {
            pos_in_backdrop: Point::new(0., 0.),
            zoom: 1.,
        }
    }
}

#[derive(Debug)]
pub struct XrayElement {
    buffer: Rc<RefCell<EffectBuffer>>,
    id: Id,
    geometry: Rectangle<f64, Logical>,
    src: Rectangle<f64, Buffer>,
    subregion: Option<TransformedRegion>,
    input_to_clip_geo: Mat3,
    clip_geo_size: Vec2,
    corner_radius: CornerRadius,
    scale: f32,
    blur: bool,
    noise: f32,
    saturation: f32,
    brightness: f32,
    contrast: f32,
    bg_color: Color32F,
    program: Option<GlesTexProgram>,
    alpha_mask: Option<XrayAlphaMask>,
    alpha: f32,
    /// What it is clipped to, with the radius of its corners, in the coordinates of `geometry`.
    clip: (Rectangle<f64, Logical>, CornerRadius),
    /// How large it is drawn in the end.
    zoom: f64,
}

#[derive(Debug, Clone)]
struct XrayAlphaMask {
    surface_tex: GlesTexture,
    surface_to_geo: Mat3,
    threshold: f32,
}

impl Xray {
    pub fn new() -> Self {
        Self {
            buffers: XrayBuffers {
                background: XrayBuffers::new_target_buffers(),
                own_background: HashMap::new(),
                backdrop: XrayBuffers::new_target_buffers(),
                own_backdrop: HashMap::new(),
            },
            backdrop_color: Color32F::TRANSPARENT,
            workspaces: Vec::new(),
            pictures: BackdropPictures::default(),
        }
    }

    pub fn render(
        &self,
        ctx: RenderCtx<GlesRenderer>,
        params: RenderParams,
        xray_pos: XrayPos,
        blur: bool,
        noise: f32,
        saturation: f32,
        brightness: f32,
        contrast: f32,
        alpha_mask: Option<AlphaMask>,
        push: &mut dyn FnMut(XrayElement),
    ) {
        let program = Shaders::get(ctx.renderer).postprocess_and_clip.clone();

        let zoom = xray_pos.zoom;
        let pos_in_backdrop = xray_pos.pos_in_backdrop.upscale(zoom);

        let (clip_geo, corner_radius) = params
            .clip
            .unwrap_or((params.geometry, CornerRadius::default()));

        let clip_offset = clip_geo.loc - params.geometry.loc;
        let clip_pos_in_backdrop = pos_in_backdrop + clip_offset.upscale(zoom);

        let geo_in_backdrop = Rectangle::new(pos_in_backdrop, params.geometry.size.upscale(zoom));

        let clip_to_surface = alpha_mask.as_ref().and_then(|mask| {
            if mask.surface_geo.size.w <= 0. || mask.surface_geo.size.h <= 0. {
                return None;
            }
            let surface_size = Vec2::new(
                mask.surface_geo.size.w as f32,
                mask.surface_geo.size.h as f32,
            );
            let clip_loc = Vec2::new(clip_geo.loc.x as f32, clip_geo.loc.y as f32);
            let surface_loc =
                Vec2::new(mask.surface_geo.loc.x as f32, mask.surface_geo.loc.y as f32);
            let clip_size_v = Vec2::new(clip_geo.size.w as f32, clip_geo.size.h as f32);
            // clip_to_surface(p) = (clip_geo.loc + p * clip_geo.size - surface_geo.loc) /
            // surface_geo.size
            let m = mask.geo_to_uv()
                * Mat3::from_scale(Vec2::ONE / surface_size)
                * Mat3::from_translation(clip_loc - surface_loc)
                * Mat3::from_scale(clip_size_v);
            Some((m, mask.surface_tex.clone(), mask.threshold))
        });

        let backdrop_size = self.buffers.backdrop[ctx.target as usize]
            .borrow()
            .logical_size();
        let backdrop_geo = Rectangle::from_size(backdrop_size);
        let intersection_with_backdrop = backdrop_geo.intersection(geo_in_backdrop);

        let mut skip_backdrop = intersection_with_backdrop.is_none();
        // What to draw of the backdrop, topmost first: whose, which part of the element, how much.
        let mut backdrops = Vec::new();

        {
            let clip_geo_size = Vec2::new(clip_geo.size.w as f32, clip_geo.size.h as f32);

            for (ws_geo, bg_color, ws_id) in &self.workspaces {
                // Only prepare the backgrounds of workspaces that the element is above.
                if !ws_geo.contains_rect(geo_in_backdrop)
                    && ws_geo.intersection(geo_in_backdrop).is_none()
                {
                    continue;
                }

                let buffer = &self.buffers.background_for(*ws_id)[ctx.target as usize];
                let mut background = buffer.borrow_mut();
                let prev = background.commit(blur);
                if !background.prepare(ctx.renderer, blur) {
                    continue;
                }
                if background.commit(blur) != prev {
                    trace!("background damaged");
                }
                let buf_size = background.logical_size();

                // If the background color is opaque, check if the workspace fully covers the
                // element. In this case, we will skip the backdrop element since it's fully
                // covered.
                //
                // FIXME: also implement some way to check if the background elements are fully
                // covered in opaque regions, and not just the niri background color is opaque
                let crop = if bg_color.is_opaque() && ws_geo.contains_rect(geo_in_backdrop) {
                    skip_backdrop = true;
                    // No need to intersect, we know it's fully covered.
                    Some(geo_in_backdrop)
                } else {
                    ws_geo.intersection(geo_in_backdrop)
                };

                let Some(crop) = crop else {
                    continue;
                };

                // If crop contains the intersection with backdrop, then the workspace fully
                // covers the backdrop, so we can skip the backdrop.
                //
                // This can happen when the overview is closed (so workspaces align left/right with
                // the backdrop) and the window is peeking out off screen to the side. In this
                // case, this off-screen part is on top of nothing, neither workspace nor backdrop,
                // but since the window doesn't fully cover the workspace, the check above doesn't
                // skip the backdrop.
                if bg_color.is_opaque()
                    && intersection_with_backdrop
                        .is_some_and(|backdrop| crop.contains_rect(backdrop))
                {
                    skip_backdrop = true;
                }

                // This can be different from zoom for surfaces that do not scale with
                // workspaces, e.g. layer-shell top and overlay layer.
                let ws_zoom = ws_geo.size / buf_size;

                let src = Rectangle::new(crop.loc - ws_geo.loc, crop.size).downscale(ws_zoom);
                let src = src.to_buffer(background.scale(), Transform::Normal, &buf_size);

                let buf_size = Vec2::new(buf_size.w as f32, buf_size.h as f32);
                let pos_against_buf = (clip_pos_in_backdrop - ws_geo.loc).downscale(ws_zoom);
                let pos_against_buf = Vec2::new(pos_against_buf.x as f32, pos_against_buf.y as f32);
                let ws_zoom_vec = Vec2::new(ws_zoom.x as f32, ws_zoom.y as f32);
                let input_to_clip_geo = Mat3::from_scale(ws_zoom_vec / zoom as f32)
                    * Mat3::from_scale(buf_size / clip_geo_size)
                    * Mat3::from_translation(-pos_against_buf / buf_size);

                let mut geometry =
                    Rectangle::new(crop.loc - geo_in_backdrop.loc, crop.size).downscale(zoom);
                geometry.loc += params.geometry.loc;

                let alpha_mask =
                    clip_to_surface
                        .as_ref()
                        .map(|(m, tex, threshold)| XrayAlphaMask {
                            surface_tex: tex.clone(),
                            surface_to_geo: *m * input_to_clip_geo,
                            threshold: *threshold,
                        });

                let elem = XrayElement {
                    buffer: buffer.clone(),
                    id: background.id(blur).clone(),
                    geometry,
                    src,
                    subregion: params.subregion.clone(),
                    input_to_clip_geo,
                    clip_geo_size,
                    corner_radius,
                    scale: params.scale as f32,
                    blur,
                    noise,
                    saturation,
                    brightness,
                    contrast,
                    bg_color: *bg_color,
                    program: program.clone(),
                    alpha_mask,
                    alpha: 1.,
                    clip: (clip_geo, corner_radius),
                    zoom,
                };
                push(elem);

                // In the overview, the workspace's own part of the backdrop.
                let within = self.pictures.within(*ws_id);
                if within > 0. && !bg_color.is_opaque() {
                    backdrops.push((self.pictures.picture_of(*ws_id), crop, within));
                    if within == 1. && ws_geo.contains_rect(geo_in_backdrop) {
                        skip_backdrop = true;
                    }
                }
            }
        }

        // If the backdrop is fully covered by opaque background, we can skip it.
        if !skip_backdrop {
            let mut covered = false;
            for (ws_id, opacity) in self.pictures.over_shared() {
                backdrops.push((Some(ws_id), geo_in_backdrop, opacity));
                covered |= opacity == 1.;
            }
            if !covered {
                backdrops.push((None, geo_in_backdrop, 1.));
            }
        }

        for (ws_id, crop, alpha) in backdrops {
            let buffer = &self.buffers.backdrop_for(ws_id)[ctx.target as usize];
            let mut backdrop = buffer.borrow_mut();
            let prev = backdrop.commit(blur);
            if !backdrop.prepare(ctx.renderer, blur) {
                continue;
            }
            if backdrop.commit(blur) != prev {
                trace!("backdrop damaged");
            }

            let buf_size = backdrop.logical_size();
            let src = crop.to_buffer(backdrop.scale(), Transform::Normal, &buf_size);

            let mut geometry = params.geometry;
            if crop != geo_in_backdrop {
                geometry =
                    Rectangle::new(crop.loc - geo_in_backdrop.loc, crop.size).downscale(zoom);
                geometry.loc += params.geometry.loc;
            }

            let mut clip_geo_in_backdrop = Rectangle::new(clip_offset, clip_geo.size).upscale(zoom);
            clip_geo_in_backdrop.loc += geo_in_backdrop.loc;

            let clip_pos_in_backdrop = Vec2::new(
                clip_geo_in_backdrop.loc.x as f32,
                clip_geo_in_backdrop.loc.y as f32,
            );
            let clip_geo_size = Vec2::new(
                clip_geo_in_backdrop.size.w as f32,
                clip_geo_in_backdrop.size.h as f32,
            );

            let buf_size = Vec2::new(buf_size.w as f32, buf_size.h as f32);
            let input_to_clip_geo = Mat3::from_scale(buf_size / clip_geo_size)
                * Mat3::from_translation(-clip_pos_in_backdrop / buf_size);

            let alpha_mask = clip_to_surface
                .as_ref()
                .map(|(m, tex, threshold)| XrayAlphaMask {
                    surface_tex: tex.clone(),
                    surface_to_geo: *m * input_to_clip_geo,
                    threshold: *threshold,
                });

            let elem = XrayElement {
                buffer: buffer.clone(),
                id: backdrop.id(blur).clone(),
                geometry,
                src,
                subregion: params.subregion.clone(),
                input_to_clip_geo,
                clip_geo_size,
                corner_radius: corner_radius.scaled_by(zoom as f32),
                scale: params.scale as f32,
                blur,
                noise,
                saturation,
                brightness,
                contrast,
                bg_color: self.backdrop_color,
                program: program.clone(),
                alpha_mask,
                alpha,
                clip: (clip_geo, corner_radius),
                zoom,
            };
            push(elem);
        }
    }
}

impl XrayElement {
    fn compute_uniforms(&self) -> [Uniform<'static>; 15] {
        let (surface_to_geo, alpha_mask_enabled, alpha_threshold) = match &self.alpha_mask {
            Some(mask) => (mask.surface_to_geo, 1i32, mask.threshold),
            None => (Mat3::IDENTITY, 0i32, 0.0),
        };

        [
            Uniform::new("niri_scale", self.scale),
            Uniform::new("geo_size", <[f32; 2]>::from(self.clip_geo_size)),
            Uniform::new("corner_radius", <[f32; 4]>::from(self.corner_radius)),
            mat3_uniform("input_to_geo", self.input_to_clip_geo),
            Uniform::new("noise", self.noise),
            Uniform::new("saturation", self.saturation),
            Uniform::new("brightness", self.brightness),
            Uniform::new("contrast", self.contrast),
            Uniform::new("bg_color", self.bg_color.components()),
            mat3_uniform("surface_to_geo", surface_to_geo),
            Uniform::new("alpha_mask_enabled", alpha_mask_enabled),
            Uniform::new("alpha_threshold", alpha_threshold),
            Uniform::new("surface_tex", ALPHA_MASK_UNIT as i32),
            Uniform::new("edge_fade", [0f32, 0., 0., 0.]),
            Uniform::new("edge_rect", [0f32, 0., 0., 0.]),
        ]
    }
}

impl Element for XrayElement {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        self.buffer.borrow().commit(self.blur)
    }

    fn damage_since(
        &self,
        scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        let size = self.geometry(scale).size;
        let changed = self.buffer.borrow().damage_since(self.blur, commit);
        let (Some(changed), false) = (changed, self.src.is_empty()) else {
            return DamageSet::from_slice(&[Rectangle::from_size(size)]);
        };
        changed
            .into_iter()
            .filter_map(|rect| {
                let part = damage_in_element(rect, self.src, size);
                part.intersection(Rectangle::from_size(size))
            })
            .collect()
    }

    fn src(&self) -> Rectangle<f64, Buffer> {
        self.src
    }

    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.geometry.to_physical_precise_round(scale)
    }

    fn alpha(&self) -> f32 {
        self.alpha
    }

    fn opaque_regions(&self, scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        // An opaque background color fills whatever the texture leaves. The shader puts it there.
        let is_opaque = self.program.is_some()
            && self.bg_color.is_opaque()
            && self.alpha == 1.
            && self.alpha_mask.is_none()
            && self.subregion.is_none();
        if !is_opaque {
            return OpaqueRegions::default();
        }

        let (clip, radius) = self.clip;
        opaque_parts(clip, radius, self.geometry(scale), scale, self.zoom).collect()
    }
}

/// Where a part of a buffer shows in an element of `size` that shows `src` of it.
fn damage_in_element(
    part: Rectangle<f64, Buffer>,
    src: Rectangle<f64, Buffer>,
    size: Size<i32, Physical>,
) -> Rectangle<i32, Physical> {
    let scale = Scale {
        x: f64::from(size.w) / src.size.w,
        y: f64::from(size.h) / src.size.h,
    };
    let loc = part.loc - src.loc;
    Rectangle::new(
        Point::from((loc.x * scale.x, loc.y * scale.y)),
        Size::from((part.size.w * scale.x, part.size.h * scale.y)),
    )
    .to_i32_up()
}

/// What is surely opaque of an element that fills `within` and is clipped to a rounded rectangle,
/// relative to the element and before it is drawn at `zoom`.
fn opaque_parts(
    clip: Rectangle<f64, Logical>,
    radius: CornerRadius,
    within: Rectangle<i32, Physical>,
    scale: Scale<f64>,
    zoom: f64,
) -> impl Iterator<Item = Rectangle<i32, Physical>> {
    // Inwards, and a pixel more, as the edge itself can be blended.
    let mut margin = 1;
    let mut inner = within;
    if zoom != 1. {
        // Zooming rounds a part's place and its size each by themselves, and the element's too. So the
        // part can end a pixel and a half further out than it should, also past the element.
        margin = (2.5 / zoom).ceil() as i32;
        inner.size.w = i32::max(inner.size.w - margin, 0);
        inner.size.h = i32::max(inner.size.h - margin, 0);
    }

    opaque_within_corners(clip, radius)
        .into_iter()
        .filter_map(move |rect| {
            let rect = rect.to_physical(scale);
            let loc = rect.loc;
            let end = rect.loc + rect.size;
            let loc = Point::new(loc.x.ceil() as i32 + margin, loc.y.ceil() as i32 + margin);
            let end = Point::new(end.x.floor() as i32 - margin, end.y.floor() as i32 - margin);
            if end.x <= loc.x || end.y <= loc.y {
                return None;
            }
            let mut rect = Rectangle::from_extremities(loc, end).intersection(inner)?;
            rect.loc -= within.loc;
            Some(rect)
        })
}

/// The parts of a rounded rectangle that its corners don't reach: a band across it from side to side
/// and the ones above and below, between the corners.
fn opaque_within_corners(
    rect: Rectangle<f64, Logical>,
    radius: CornerRadius,
) -> [Rectangle<f64, Logical>; 3] {
    let (w, h) = (rect.size.w, rect.size.h);
    let top = f64::from(f32::max(radius.top_left, radius.top_right)).min(h);
    let bottom = f64::from(f32::max(radius.bottom_left, radius.bottom_right)).min(h);
    let band = |left: f32, right: f32, y: f64, height: f64| {
        let (left, right) = (f64::from(left), f64::from(right));
        let loc = rect.loc + Point::new(left, y);
        Rectangle::new(loc, Size::new(f64::max(w - left - right, 0.), height))
    };
    if top + bottom > h {
        // A corner at the top of one side reaches below the top of a corner on the other.
        let left = f32::max(radius.top_left, radius.bottom_left);
        let right = f32::max(radius.top_right, radius.bottom_right);
        return [
            band(left, right, h - bottom, top + bottom - h),
            band(radius.top_left, radius.top_right, 0., h - bottom),
            band(radius.bottom_left, radius.bottom_right, top, h - top),
        ];
    }
    [
        band(0., 0., top, h - top - bottom),
        band(radius.top_left, radius.top_right, 0., top),
        band(radius.bottom_left, radius.bottom_right, h - bottom, bottom),
    ]
}

impl RenderElement<GlesRenderer> for XrayElement {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        _opaque_regions: &[Rectangle<i32, Physical>],
        _cache: Option<&UserDataMap>,
    ) -> Result<(), GlesError> {
        let mut buffer = self.buffer.borrow_mut();
        let texture = match buffer.render(frame, self.blur) {
            Ok(x) => x,
            Err(err) => {
                warn!("error rendering effect buffer: {err:?}");
                return Ok(());
            }
        };

        // FIXME: avoid reallocating a fresh Vec here somehow.
        let mut filtered_damage = Vec::new();
        let damage = if let Some(subregion) = &self.subregion {
            let src_to_geo = self.geometry.size / self.src.size;

            // Compute crop in geometry coordinates.
            let mut crop = src;
            crop.loc -= self.src.loc;
            crop = crop.upscale(src_to_geo);
            let mut crop = crop.to_logical(1., Transform::Normal, &Size::default());

            // Then convert to subregion coordinates.
            crop.loc += self.geometry.loc;

            subregion.filter_damage(crop, dst, damage, &mut filtered_damage);

            if filtered_damage.is_empty() {
                return Ok(());
            }
            &filtered_damage[..]
        } else {
            damage
        };

        // The texture can be smaller than what it is a picture of.
        let src = src.upscale(buffer.texture_scale(self.blur));

        let uniforms = self.program.is_some().then(|| self.compute_uniforms());
        let uniforms = uniforms.as_ref().map_or(&[][..], |x| &x[..]);

        let surface_tex_id = self
            .alpha_mask
            .as_ref()
            .filter(|_| self.program.is_some())
            .map(|m| m.surface_tex.tex_id());
        if let Some(tex_id) = surface_tex_id {
            frame.with_context(|gl| unsafe {
                aux_texture::bind(gl, ALPHA_MASK_UNIT, tex_id, ffi::CLAMP_TO_EDGE);
            })?;
        }

        let result = frame.render_texture_from_to(
            &texture,
            src,
            dst,
            damage,
            // FIXME: opaque regions need to be filtered like damage.
            &[],
            Transform::Normal,
            self.alpha,
            self.program.as_ref(),
            uniforms,
        );

        if surface_tex_id.is_some() {
            frame.with_context(|gl| unsafe { aux_texture::unbind(gl, ALPHA_MASK_UNIT) })?;
        }

        result
    }
}

impl<'render> RenderElement<TtyRenderer<'render>> for XrayElement {
    fn draw(
        &self,
        frame: &mut TtyFrame<'_, '_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
        cache: Option<&UserDataMap>,
    ) -> Result<(), TtyRendererError<'render>> {
        let gles_frame = frame.as_gles_frame();
        RenderElement::<GlesRenderer>::draw(
            &self,
            gles_frame,
            src,
            dst,
            damage,
            opaque_regions,
            cache,
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn element(clip: Rectangle<f64, Logical>, radius: f32) -> XrayElement {
        XrayElement {
            buffer: Rc::new(RefCell::new(EffectBuffer::new())),
            id: Id::new(),
            geometry: clip,
            src: Rectangle::default(),
            subregion: None,
            input_to_clip_geo: Mat3::IDENTITY,
            clip_geo_size: Vec2::ONE,
            corner_radius: CornerRadius::from(radius),
            scale: 1.,
            blur: true,
            noise: 0.,
            saturation: 1.,
            brightness: 1.,
            contrast: 1.,
            bg_color: Color32F::BLACK,
            program: None,
            alpha_mask: None,
            alpha: 1.,
            clip: (clip, CornerRadius::from(radius)),
            zoom: 1.,
        }
    }

    #[test]
    fn opaque_parts_stay_clear_of_the_corners() {
        let rect = Rectangle::new(Point::new(10., 20.), Size::new(300., 200.));
        let radius = CornerRadius {
            top_left: 12.,
            top_right: 20.,
            bottom_right: 0.,
            bottom_left: 8.,
        };
        let parts = opaque_within_corners(rect, radius);
        let covered = |x: f64, y: f64| parts.iter().any(|r| r.contains(Point::new(x, y)));
        // The corners' own squares are left out, and all the rest is in, once.
        assert!(!covered(11., 21.) && !covered(21., 31.));
        assert!(!covered(309., 21.) && !covered(291., 39.));
        assert!(!covered(11., 219.));
        assert!(covered(309., 219.) && covered(23., 21.) && covered(160., 120.));
        let area: f64 = parts.iter().map(|r| r.size.w * r.size.h).sum();
        assert_eq!(area, 300. * 200. - (32. * 20.) - (8. * 8.));

        // Corners that take up all of it leave nothing, and nothing negative.
        for part in opaque_within_corners(rect, CornerRadius::from(400.)) {
            assert!(part.size.w * part.size.h == 0. && part.size.w >= 0. && part.size.h >= 0.);
        }
    }

    #[test]
    fn corners_that_reach_past_each_other_are_left_out() {
        let rect = Rectangle::from_size(Size::new(200., 40.));
        let radius = CornerRadius {
            top_left: 30.,
            top_right: 0.,
            bottom_right: 30.,
            bottom_left: 0.,
        };
        for part in opaque_within_corners(rect, radius) {
            for corner in [Point::new(0., 0.), Point::new(170., 10.)] {
                let corner = Rectangle::new(corner, Size::new(30., 30.));
                assert!(part.intersection(corner).is_none_or(|x| x.is_empty()));
            }
        }
    }

    #[test]
    fn zoomed_out_the_opaque_parts_stay_within_what_is_drawn() {
        for zoom in [0.25, 0.35, 0.5, 0.62, 0.75] {
            for (x, w) in (0..400).map(|i| (i % 7, 500 + i)) {
                // Cropped on the right, where the clip goes on.
                let within = Rectangle::new(Point::new(x, 0), Size::new(w, 300));
                let clip = Rectangle::new(Point::new(f64::from(x), 0.), Size::new(1200., 300.));
                let radius = CornerRadius::from(12.);
                let parts = opaque_parts(clip, radius, within, Scale::from(1.), zoom);
                let mut any = false;
                for part in parts {
                    any = true;
                    // As a RescaleRenderElement does.
                    let part = part.to_f64().upscale(zoom).to_i32_round::<i32>();
                    let drawn = within.to_f64().upscale(zoom).to_i32_round::<i32>();
                    let end = part.loc + part.size;
                    assert!(end.x <= drawn.size.w, "{zoom} {within:?} {part:?}");
                    assert!(end.y < drawn.size.h, "{zoom} {within:?} {part:?}");
                    assert!(part.loc.y >= 1, "{zoom} {within:?} {part:?}");
                }
                assert!(any);
            }
        }
    }

    #[test]
    fn without_the_shader_nothing_is_said_to_be_opaque() {
        let clip = Rectangle::new(Point::new(0., 0.), Size::new(300., 200.));
        // The background color is the shader's to draw.
        assert!(element(clip, 0.)
            .opaque_regions(Scale::from(1.5))
            .is_empty());
    }
}
