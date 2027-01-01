use std::sync::{Arc, Mutex};

use glam::{Mat3, Vec2};
use niri_config::CornerRadius;
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture};
use smithay::backend::renderer::utils::{import_surface, RendererSurfaceStateUserData};
use smithay::backend::renderer::Renderer as _;
use smithay::utils::{Logical, Point, Rectangle, Scale};
use smithay::wayland::compositor::{with_states, SurfaceData};
use wayland_server::protocol::wl_surface::WlSurface;

use crate::handlers::background_effect::get_cached_blur_region;
use crate::niri_render_elements;
use crate::render_helpers::blur::BlurOptions;
use crate::render_helpers::damage::ExtraDamage;
use crate::render_helpers::framebuffer_effect::{FramebufferEffect, FramebufferEffectElement};
use crate::render_helpers::xray::{XrayElement, XrayPos};
use crate::render_helpers::RenderCtx;
use crate::utils::region::{cluster_rects, TransformedRegion};
use crate::utils::surface_geo;

#[derive(Debug)]
pub struct BackgroundEffect {
    /// Non-xray effects: one per blur cluster when the surface sets a blur region, otherwise
    /// just the first.
    nonxray: Vec<FramebufferEffect>,
    /// Clusters of the surface's blur region, for the non-xray effect.
    clusters: Option<BlurClusters>,
    /// Damage when options change.
    damage: ExtraDamage,
    /// Corner radius for clipping.
    ///
    /// Stored here in addition to `RenderParams` to damage when it changes.
    // FIXME: would be good to remove this duplication of radius.
    corner_radius: CornerRadius,
    blur_config: niri_config::Blur,
    options: Options,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Options {
    pub blur: bool,
    pub xray: bool,
    pub ignore_opacity: Option<f64>,
    pub noise: Option<f64>,
    pub saturation: Option<f64>,
    pub brightness: Option<f64>,
    pub contrast: Option<f64>,
}

impl Options {
    fn is_visible(&self) -> bool {
        self.xray
            || self.blur
            || self.noise.is_some_and(|x| x > 0.)
            || self.saturation.is_some_and(|x| x != 1.)
            || self.brightness.is_some_and(|x| x != 1.)
            || self.contrast.is_some_and(|x| x != 1.)
    }
}

/// Render-time parameters.
#[derive(Debug)]
pub struct RenderParams {
    /// Geometry of the background effect.
    pub geometry: Rectangle<f64, Logical>,
    /// Effect subregion, will be clipped to `geometry`.
    ///
    /// `subregion.iter()` should return `geometry`-relative rectangles.
    pub subregion: Option<TransformedRegion>,
    /// Geometry and radius for clipping in the same coordinate space as `geometry`.
    pub clip: Option<(Rectangle<f64, Logical>, CornerRadius)>,
    /// Scale to use for rounding to physical pixels.
    pub scale: f64,
}

impl RenderParams {
    fn fit_clip_radius(&mut self) {
        if let Some((geo, radius)) = &mut self.clip {
            // HACK: increase radius to avoid slight bleed on rounded corners.
            *radius = radius.expanded_by(1.);

            *radius = radius.fit_to(geo.size.w as f32, geo.size.h as f32);
        }
    }
}

niri_render_elements! {
    BackgroundEffectElement => {
        FramebufferEffect = FramebufferEffectElement,
        Xray = XrayElement,
        ExtraDamage = ExtraDamage,
    }
}

impl BackgroundEffectElement {
    /// Fades the effect, for a surface that is fading in. An xray one is always there in full.
    pub fn with_alpha(self, alpha: f32) -> Self {
        match self {
            Self::FramebufferEffect(elem) => elem.with_alpha(alpha).into(),
            elem => elem,
        }
    }
}

impl BackgroundEffect {
    pub fn new() -> Self {
        Self {
            nonxray: vec![FramebufferEffect::new()],
            clusters: None,
            damage: ExtraDamage::new(),
            corner_radius: CornerRadius::default(),
            blur_config: niri_config::Blur::default(),
            options: Options::default(),
        }
    }

    /// Damage the background effect, for example when a blur subregion changes.
    pub fn damage(&mut self) {
        self.damage.damage_all();
        self.damage_nonxray();
    }

    fn damage_nonxray(&mut self) {
        for effect in &mut self.nonxray {
            effect.damage();
        }
    }

    pub fn update_config(&mut self, config: niri_config::Blur) {
        if self.blur_config == config {
            return;
        }

        self.blur_config = config;
        self.damage.damage_all();
        self.damage_nonxray();
    }

    pub fn update_render_elements(
        &mut self,
        corner_radius: CornerRadius,
        effect: niri_config::BackgroundEffect,
        has_blur_region: bool,
    ) {
        // If the surface explicitly requests a blur region, default blur to true.
        let blur = if has_blur_region {
            effect.blur != Some(false)
        } else {
            effect.blur == Some(true)
        };

        let mut options = Options {
            blur,
            xray: effect.xray == Some(true),
            ignore_opacity: effect.ignore_opacity,
            noise: effect.noise,
            saturation: effect.saturation,
            brightness: effect.brightness,
            contrast: effect.contrast,
        };

        // If we have some background effect but xray wasn't explicitly set, default it to true
        // since it's cheaper.
        if options.is_visible() && effect.xray.is_none() {
            options.xray = true;
        }

        if self.options == options && self.corner_radius == corner_radius {
            return;
        }

        self.options = options;
        self.corner_radius = corner_radius;
        self.damage.damage_all();
        self.damage_nonxray();
    }

    pub fn is_visible(&self) -> bool {
        self.options.is_visible()
    }

    pub fn render(
        &mut self,
        ctx: RenderCtx<GlesRenderer>,
        ns: Option<usize>,
        mut params: RenderParams,
        xray_pos: XrayPos,
        alpha_mask: Option<AlphaMask>,
        push: &mut dyn FnMut(BackgroundEffectElement),
    ) {
        if !self.is_visible() {
            return;
        }

        if let Some(clip) = &mut params.clip {
            clip.1 = self.corner_radius;
        }
        params.fit_clip_radius();

        let damage = self.damage.render(params.geometry);

        // Use noise/saturation from options, falling back to blur defaults if blurred, and
        // to no effect if not blurred.
        let blur = self.options.blur && !self.blur_config.off;
        let blur_options = blur.then_some(BlurOptions::from(self.blur_config));
        let noise = if blur { self.blur_config.noise } else { 0. };
        let noise = self.options.noise.unwrap_or(noise) as f32;
        let saturation = if blur {
            self.blur_config.saturation
        } else {
            1.
        };
        let saturation = self.options.saturation.unwrap_or(saturation) as f32;
        let (brightness, contrast) = if blur {
            (self.blur_config.brightness, self.blur_config.contrast)
        } else {
            (1., 1.)
        };
        let brightness = self.options.brightness.unwrap_or(brightness) as f32;
        let contrast = self.options.contrast.unwrap_or(contrast) as f32;

        let alpha_mask = match (self.options.ignore_opacity, alpha_mask) {
            (Some(threshold), Some(mut m)) => {
                m.threshold = threshold as f32;
                Some(m)
            }
            _ => None,
        };

        if self.options.xray {
            let Some(xray) = ctx.xray else {
                return;
            };

            push(damage.into());
            xray.render(
                ctx,
                params,
                xray_pos,
                blur,
                noise,
                saturation,
                brightness,
                contrast,
                alpha_mask,
                &mut |elem| push(elem.into()),
            );
        } else {
            let effect = NonxrayEffect {
                blur_options,
                noise,
                saturation,
                brightness,
                contrast,
                alpha_mask,
            };
            self.render_nonxray(ns, params, effect, push);
        }
    }

    /// Renders the non-xray effect, one element per cluster of the blur region.
    ///
    /// A non-xray element captures and blurs its whole geometry, and any damage under it damages
    /// all of it. Clients often set one blur region over a large surface (a full-screen shell
    /// layer with a bar on it), so a single element sized to the surface turned every update
    /// anywhere on screen into a full-screen recapture and blur. Elements sized to the region's
    /// clusters only react to damage near what they actually blur.
    fn render_nonxray(
        &mut self,
        ns: Option<usize>,
        params: RenderParams,
        effect: NonxrayEffect,
        push: &mut dyn FnMut(BackgroundEffectElement),
    ) {
        let NonxrayEffect {
            blur_options,
            noise,
            saturation,
            brightness,
            contrast,
            alpha_mask,
        } = effect;

        let geometries = params
            .subregion
            .as_ref()
            .and_then(|subregion| self.cluster_geometries(subregion, &params));

        let Some(geometries) = geometries else {
            let elem = self.nonxray[0].render(
                ns,
                params,
                blur_options,
                noise,
                saturation,
                brightness,
                contrast,
                alpha_mask,
            );
            push(elem.into());
            return;
        };

        let subregion = params
            .subregion
            .as_ref()
            .expect("clusters come from the subregion");
        let clusters = &self
            .clusters
            .as_ref()
            .expect("clusters were just computed")
            .clusters;
        for ((effect, cluster), geometry) in self.nonxray.iter().zip(clusters).zip(geometries) {
            let Some(geometry) = geometry else {
                continue;
            };
            let cluster_params = RenderParams {
                geometry,
                subregion: Some(TransformedRegion {
                    rects: cluster.clone(),
                    scale: subregion.scale,
                    offset: subregion.offset,
                }),
                clip: params.clip,
                scale: params.scale,
            };
            let elem = effect.render(
                ns,
                cluster_params,
                blur_options,
                noise,
                saturation,
                brightness,
                contrast,
                alpha_mask.clone(),
            );
            push(elem.into());
        }
    }

    /// Updates the blur region's clusters and returns each one's element geometry, or `None` to
    /// fall back to a single element over the whole geometry.
    fn cluster_geometries(
        &mut self,
        subregion: &TransformedRegion,
        params: &RenderParams,
    ) -> Option<Vec<Option<Rectangle<f64, Logical>>>> {
        let up_to_date = self.clusters.as_ref().is_some_and(|c| {
            Arc::ptr_eq(&c.source, &subregion.rects) || c.source == subregion.rects
        });
        if !up_to_date {
            let clusters = cluster_rects(&subregion.rects, BLUR_CLUSTER_GAP)
                .into_iter()
                .map(Arc::new)
                .collect();
            self.clusters = Some(BlurClusters {
                source: subregion.rects.clone(),
                clusters,
            });
        }
        let clusters = &self.clusters.as_ref()?.clusters;

        // Many separate pieces would mean many captures; one element over everything is cheaper.
        if clusters.is_empty() || clusters.len() > MAX_BLUR_CLUSTERS {
            return None;
        }
        while self.nonxray.len() < clusters.len() {
            self.nonxray.push(FramebufferEffect::new());
        }

        let scale = params.scale;
        let geometries = clusters
            .iter()
            .map(|rects| {
                let bbox = rects
                    .iter()
                    .copied()
                    .reduce(|a, b| a.merge(b))
                    .expect("clusters are never empty");

                // Transform like TransformedRegion::iter(), round outwards to physical pixels so the
                // region is covered whole, then clip to the geometry.
                //
                // Not padded by the blur's reach: the blur clamps at the cluster's edges instead
                // of sampling what lies just outside. Padding would reach into whatever sits
                // beside the region (windows right under a bar), and clients damage their whole
                // surface on every update, so any update there would recapture the cluster again.
                let bbox = bbox.to_f64();
                let a = bbox.loc.upscale(subregion.scale) + subregion.offset;
                let b =
                    (bbox.loc + bbox.size.to_point()).upscale(subregion.scale) + subregion.offset;
                let a =
                    Point::from(((a.x * scale).floor(), (a.y * scale).floor())).downscale(scale);
                let b = Point::from(((b.x * scale).ceil(), (b.y * scale).ceil())).downscale(scale);
                Rectangle::from_extremities(a, b).intersection(params.geometry)
            })
            .collect();
        Some(geometries)
    }
}

/// Most blur clusters a surface gets its own elements for.
const MAX_BLUR_CLUSTERS: usize = 16;

/// Blur region pieces this close (logical pixels, surface-local) share a cluster.
const BLUR_CLUSTER_GAP: i32 = 8;

#[derive(Debug)]
struct BlurClusters {
    /// The blur region the clusters were computed from.
    source: Arc<Vec<Rectangle<i32, Logical>>>,
    clusters: Vec<Arc<Vec<Rectangle<i32, Logical>>>>,
}

/// Non-xray effect parameters, resolved from the options and the blur config.
struct NonxrayEffect {
    blur_options: Option<BlurOptions>,
    noise: f32,
    saturation: f32,
    brightness: f32,
    contrast: f32,
    alpha_mask: Option<AlphaMask>,
}

/// Texture unit the alpha-mask surface texture is bound to (`surface_tex` sampler).
pub const ALPHA_MASK_UNIT: u32 = 1;

#[derive(Debug, Clone)]
pub struct AlphaMask {
    pub surface_tex: GlesTexture,
    pub surface_geo: Rectangle<f64, Logical>,
    pub threshold: f32,
}

impl AlphaMask {
    /// Matrix mapping normalized surface-geometry coordinates (0..1 across `surface_geo`, y
    /// down) to texture UVs, accounting for y-inverted (EGL/dmabuf) surface textures.
    pub fn geo_to_uv(&self) -> Mat3 {
        if self.surface_tex.is_y_inverted() {
            Mat3::from_translation(Vec2::new(0., 1.)) * Mat3::from_scale(Vec2::new(1., -1.))
        } else {
            Mat3::IDENTITY
        }
    }
}

fn render_params_for_tile(
    geometry: Rectangle<f64, Logical>,
    scale: f64,
    clip_to_geometry: bool,
    block_out: bool,
    blur_region: Option<Arc<Vec<Rectangle<i32, Logical>>>>,
    surface_geo: Rectangle<f64, Logical>,
    surface_anim_scale: Scale<f64>,
) -> Option<RenderParams> {
    // Effects not requested by the surface itself are drawn to match the geometry.
    let mut clip = true;

    let mut effect_geometry = geometry;
    let mut subregion = None;
    if let Some(rects) = blur_region {
        if rects.is_empty() {
            // Surface has a set, but empty blur region.
            return None;
        } else {
            // If the surface itself requests the effects, apply different defaults.
            clip = clip_to_geometry;

            // Use geometry-shaped blur for blocked-out windows to avoid unintentionally
            // leaking any surface shapes. We render those windows as geometry-shaped solid
            // rectangles anyway.
            if block_out {
                clip = true;
            } else {
                let mut surface_geo = surface_geo.upscale(surface_anim_scale);
                surface_geo.loc += geometry.loc;

                subregion = Some(TransformedRegion {
                    rects,
                    scale: surface_anim_scale,
                    offset: surface_geo.loc,
                });

                surface_geo = surface_geo
                    .to_physical_precise_round(scale)
                    .to_logical(scale);
                effect_geometry = surface_geo;
            }
        }
    }

    // This corner radius is reset to self.corner_radius in render().
    let clip = clip.then_some((geometry, CornerRadius::default()));

    Some(RenderParams {
        geometry: effect_geometry,
        subregion,
        clip,
        scale,
    })
}

/// Per-surface background effect stored in its data map.
struct SurfaceBackgroundEffect(Mutex<BackgroundEffect>);

impl SurfaceBackgroundEffect {
    fn get(states: &SurfaceData) -> &Self {
        states
            .data_map
            .get_or_insert(|| SurfaceBackgroundEffect(Mutex::new(BackgroundEffect::new())))
    }
}

pub fn damage_surface(states: &SurfaceData) {
    if let Some(effect) = states.data_map.get::<SurfaceBackgroundEffect>() {
        effect.0.lock().unwrap().damage();
    }
}

pub fn render_for_tile(
    ctx: RenderCtx<GlesRenderer>,
    ns: Option<usize>,
    geometry: Rectangle<f64, Logical>,
    scale: f64,
    clip_to_geometry: bool,
    surface: &WlSurface,
    surface_off: Point<f64, Logical>,
    surface_anim_scale: Scale<f64>,
    blur_config: niri_config::Blur,
    radius: CornerRadius,
    effect: niri_config::BackgroundEffect,
    should_block_out: bool,
    xray_pos: XrayPos,
    push: &mut dyn FnMut(BackgroundEffectElement),
) {
    with_states(surface, |states| {
        let background_effect = SurfaceBackgroundEffect::get(states);
        let mut background_effect = background_effect.0.lock().unwrap();

        let blur_region = get_cached_blur_region(states);
        let has_blur_region = blur_region.as_ref().is_some_and(|r| !r.is_empty());

        background_effect.update_config(blur_config);
        background_effect.update_render_elements(radius, effect, has_blur_region);

        if !background_effect.is_visible() {
            return;
        }

        let mut surface_geo_logical = surface_geo(states).unwrap_or_default().to_f64();
        surface_geo_logical.loc += surface_off;

        let alpha_mask = if background_effect.options.ignore_opacity.is_some() && !should_block_out
        {
            let _ = import_surface(ctx.renderer, states);
            let data = states.data_map.get::<RendererSurfaceStateUserData>();
            let texture = data.and_then(|data| {
                data.lock()
                    .unwrap()
                    .texture(ctx.renderer.context_id())
                    .cloned()
            });

            let mut mask_geo = surface_geo_logical.upscale(surface_anim_scale);
            mask_geo.loc += geometry.loc;

            texture.map(|surface_tex| AlphaMask {
                surface_tex,
                surface_geo: mask_geo,
                threshold: 0.0,
            })
        } else {
            None
        };

        let Some(params) = render_params_for_tile(
            geometry,
            scale,
            clip_to_geometry,
            should_block_out,
            blur_region,
            surface_geo_logical,
            surface_anim_scale,
        ) else {
            return;
        };

        let xray_pos = xray_pos.offset(params.geometry.loc - geometry.loc);
        background_effect.render(ctx, ns, params, xray_pos, alpha_mask, push);
    });
}
