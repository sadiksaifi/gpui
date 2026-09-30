// todo("windows"): remove
#![cfg_attr(windows, allow(dead_code))]

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{
    AtlasTextureId, AtlasTile, Background, Bounds, ClientFrame, ContentMask, Corners, DevicePixels,
    Edges, HitboxId, Hsla, NativeViewId, Path, PathTiles, Pixels, Point, Radians, Rgba,
    ScaledPixels, Size, TimedTransformation, bounds_tree::BoundsTree, point,
};
use smallvec::SmallVec;
use std::{
    collections::VecDeque, fmt::Debug, iter::Peekable, ops::Range, rc::Rc, slice, time::Duration,
};

#[expect(missing_docs)]
pub type DrawOrder = u32;

/// A boolean stored as a `u32` so that GPU-facing structs contain no
/// compiler-inserted padding bytes, which would be undefined behavior to
/// reinterpret as `&[u8]` when writing instance buffers. Guaranteed to be
/// `0` or `1` by construction; shaders read it as a `u32`/`uint`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
#[repr(transparent)]
pub struct PaddedBool32(u32);

impl From<bool> for PaddedBool32 {
    fn from(value: bool) -> Self {
        PaddedBool32(value as u32)
    }
}

impl PaddedBool32 {
    /// The wrapped boolean.
    pub fn as_bool(self) -> bool {
        self.0 != 0
    }
}

struct Layer {
    /// Index of the layer's `StartLayer` in the scene's paint operations.
    start: usize,
    primitives: SmallVec<[Range<usize>; 1]>,
    bounds: Bounds<ScaledPixels>,
    max_kind: PrimitiveKind,
    max_shared_kind: PrimitiveKind,
    /// Whether a native view was painted in the layer, which then can't be
    /// drawn as one: what was painted after the view has to cover it.
    has_native_view: bool,
}

#[derive(Default)]
#[expect(missing_docs)]
pub struct Scene {
    pub(crate) paint_operations: Vec<PaintOperation>,
    primitive_bounds: BoundsTree,
    layer_stack: Vec<usize>,
    layers: VecDeque<Layer>,
    /// Draw orders assigned by `primitive_bounds` start after this order. A backdrop
    /// filter reads everything painted before it, so it ends the current interval.
    interval_start_order: DrawOrder,
    max_order: DrawOrder,
    pub backdrop_filters: Vec<BackdropFilter>,
    pub shadows: Vec<Shadow>,
    pub quads: Vec<Quad>,
    pub paths: Vec<PaintedPath>,
    pub underlines: Vec<Underline>,
    pub monochrome_sprites: Vec<MonochromeSprite>,
    pub subpixel_sprites: Vec<SubpixelSprite>,
    pub polychrome_sprites: Vec<PolychromeSprite>,
    pub surfaces: Vec<PaintSurface>,
    pub native_views: Vec<PaintNativeView>,
    animations: Vec<SpriteAnimation>,
    /// Applied by the renderer after every primitive. See [`ClientFrame`].
    pub client_frame: Option<ScaledClientFrame>,
}

#[expect(missing_docs)]
impl Scene {
    pub fn clear(&mut self) {
        self.paint_operations.clear();
        self.primitive_bounds.clear();
        self.layer_stack.clear();
        self.layers.clear();
        self.interval_start_order = 0;
        self.max_order = 0;
        self.backdrop_filters.clear();
        self.paths.clear();
        self.shadows.clear();
        self.quads.clear();
        self.underlines.clear();
        self.monochrome_sprites.clear();
        self.subpixel_sprites.clear();
        self.polychrome_sprites.clear();
        self.surfaces.clear();
        self.native_views.clear();
        self.animations.clear();
        self.client_frame = None;
    }

    /// Inserts a sprite that [`Self::advance_animations`] keeps moving. The
    /// sprite's color is taken as its color before the animation's alpha.
    pub(crate) fn insert_animated_sprite(
        &mut self,
        mut sprite: MonochromeSprite,
        mut animation: SpriteAnimation,
    ) {
        sprite.animation = SpriteAnimationId(self.animations.len() as u32);
        animation.base_color = sprite.color;
        if self.try_insert_primitive(sprite.into()) {
            self.animations.push(animation);
        }
    }

    /// How long the window may wait between presents of this scene while only
    /// its animations need a frame: `None` when nothing in it animates, and
    /// zero when an animation wants every frame.
    pub(crate) fn animation_frame_interval(&self) -> Option<Duration> {
        self.animations
            .iter()
            .map(|animation| {
                animation
                    .transformation
                    .min_frame_interval()
                    .unwrap_or_default()
            })
            .min()
    }

    /// Moves every animated sprite to its pose at `elapsed` time on the app's
    /// synced animation clock, without the scene being rebuilt.
    pub(crate) fn advance_animations(&mut self, elapsed: Duration) {
        for animation in &self.animations {
            let Some(sprite) = self.monochrome_sprites.get_mut(animation.sprite_index) else {
                continue;
            };
            let pose = animation.transformation.at(elapsed);
            sprite.transformation = pose.into_matrix(animation.center, animation.scale_factor);
            sprite.color = animation.base_color.opacity(pose.alpha_factor());
        }
    }

    pub fn len(&self) -> usize {
        self.paint_operations.len()
    }

    pub fn push_layer(&mut self) {
        self.layer_stack.push(self.layers.len());
        self.layers.push_back(Layer {
            start: self.paint_operations.len(),
            primitives: SmallVec::new(),
            bounds: Bounds::default(),
            max_kind: PrimitiveKind::Shadow,
            max_shared_kind: PrimitiveKind::NativeView,
            has_native_view: false,
        });
        self.paint_operations.push(PaintOperation::StartLayer(None));
    }

    pub fn pop_layer(&mut self) {
        let layer = self.layer_stack.pop().map(|index| &self.layers[index]);
        // A layer whose primitives fill everything after its start has no
        // nested layers, so replaying it can insert them all with these bounds.
        if let Some(layer) = layer
            && !layer.has_native_view
            && layer.primitives.as_slice() == [layer.start + 1..self.paint_operations.len()]
        {
            self.paint_operations[layer.start] = PaintOperation::StartLayer(Some(LayerBounds {
                bounds: layer.bounds,
                max_kind: layer.max_kind,
                max_shared_kind: layer.max_shared_kind,
            }));
        }
        if self.layer_stack.is_empty() {
            let paint_operations = std::mem::take(&mut self.paint_operations);
            while let Some(layer) = self.layers.pop_front() {
                self.insert_layer(layer, &paint_operations);
            }
            self.paint_operations = paint_operations;
        }
        self.paint_operations.push(PaintOperation::EndLayer);
    }

    fn insert_layer(&mut self, layer: Layer, paint_operations: &[PaintOperation]) {
        if layer.primitives.is_empty() {
            return;
        }
        if layer.has_native_view {
            self.insert_layer_around_native_views(layer, paint_operations);
            return;
        }
        let order = self.insert_bounds(layer.bounds, layer.max_kind, layer.max_shared_kind);
        for range in layer.primitives {
            for operation in &paint_operations[range] {
                if let PaintOperation::Primitive(primitive) = operation {
                    self.push_primitive(primitive, order);
                }
            }
        }
    }

    /// Inserts a layer that a native view was painted in.
    ///
    /// A layer's primitives share one place in the drawing order, where they
    /// are drawn by kind and not in the order they were painted. A native
    /// view erases what is drawn before it, so the layer is inserted in parts:
    /// what was painted before each view, the view, and what was painted after.
    fn insert_layer_around_native_views(
        &mut self,
        layer: Layer,
        paint_operations: &[PaintOperation],
    ) {
        let mut part = Vec::new();
        for index in layer.primitives.into_iter().flatten() {
            let PaintOperation::Primitive(primitive) = &paint_operations[index] else {
                continue;
            };
            if primitive.kind() == PrimitiveKind::NativeView {
                self.insert_layer_part(&part);
                part.clear();
                self.insert_layer_part(&[primitive]);
            } else {
                part.push(primitive);
            }
        }
        self.insert_layer_part(&part);
    }

    fn insert_layer_part(&mut self, primitives: &[&Primitive]) {
        let Some(first) = primitives.first() else {
            return;
        };
        let mut bounds = first.clipped_bounds();
        let mut max_kind = PrimitiveKind::Shadow;
        let mut max_shared_kind = PrimitiveKind::NativeView;
        for primitive in primitives {
            let kind = primitive.kind();
            bounds = bounds.join(&primitive.clipped_bounds());
            max_kind = max_kind.max(kind);
            max_shared_kind = max_shared_kind.min(kind.max_shared_kind());
        }
        let order = self.insert_bounds(bounds, max_kind, max_shared_kind);
        for primitive in primitives {
            self.push_primitive(primitive, order);
        }
    }

    pub fn insert_primitive(&mut self, primitive: impl Into<Primitive>) {
        self.try_insert_primitive(primitive.into());
    }

    /// Returns whether the primitive was kept, rather than clipped away.
    fn try_insert_primitive(&mut self, primitive: Primitive) -> bool {
        let clipped_bounds = primitive.clipped_bounds();
        if clipped_bounds.is_empty() {
            return false;
        }

        if let Primitive::BackdropFilter(filter) = &primitive {
            self.insert_backdrop_filter(*filter);
            self.paint_operations
                .push(PaintOperation::Primitive(primitive));
            return true;
        }

        let kind = primitive.kind();
        if let Some(&layer) = self.layer_stack.last() {
            let layer = &mut self.layers[layer];
            layer.bounds = layer.bounds.join(&clipped_bounds);
            layer.max_kind = layer.max_kind.max(kind);
            layer.max_shared_kind = layer.max_shared_kind.min(kind.max_shared_kind());
            layer.has_native_view |= kind == PrimitiveKind::NativeView;
            let index = self.paint_operations.len();
            match layer.primitives.last_mut() {
                Some(range) if range.end == index => range.end += 1,
                _ => layer.primitives.push(index..index + 1),
            }
        } else {
            let order = self.insert_bounds(clipped_bounds, kind, kind.max_shared_kind());
            self.push_primitive(&primitive, order);
        }
        self.paint_operations
            .push(PaintOperation::Primitive(primitive));
        true
    }

    fn insert_bounds(
        &mut self,
        bounds: Bounds<ScaledPixels>,
        kind: PrimitiveKind,
        max_shared_kind: PrimitiveKind,
    ) -> DrawOrder {
        let order =
            self.interval_start_order + self.primitive_bounds.insert(bounds, kind, max_shared_kind);
        self.max_order = self.max_order.max(order);
        order
    }

    /// Inserts a filter as a barrier: it draws after everything painted so far and
    /// before everything painted later, regardless of spatial overlap.
    ///
    /// Layers share one draw order for everything painted in them, so the parts of
    /// the open layers painted before the filter are inserted now, and only what
    /// they paint later shares an order above it.
    fn insert_backdrop_filter(&mut self, mut filter: BackdropFilter) {
        if !self.layers.is_empty() {
            let paint_operations = std::mem::take(&mut self.paint_operations);
            for index in 0..self.layers.len() {
                let layer = &mut self.layers[index];
                let painted = Layer {
                    start: layer.start,
                    primitives: std::mem::take(&mut layer.primitives),
                    bounds: layer.bounds,
                    max_kind: layer.max_kind,
                    max_shared_kind: layer.max_shared_kind,
                    has_native_view: layer.has_native_view,
                };
                layer.bounds = Bounds::default();
                layer.max_kind = PrimitiveKind::Shadow;
                layer.max_shared_kind = PrimitiveKind::NativeView;
                layer.has_native_view = false;
                self.insert_layer(painted, &paint_operations);
            }
            self.paint_operations = paint_operations;
        }

        self.max_order += 1;
        filter.order = self.max_order;
        self.backdrop_filters.push(filter);
        self.primitive_bounds.clear();
        self.interval_start_order = self.max_order;
    }

    #[inline]
    fn push_primitive(&mut self, primitive: &Primitive, order: DrawOrder) {
        match primitive {
            Primitive::BackdropFilter(_) => {
                unreachable!("backdrop filters are ordered as barriers, never in a layer")
            }
            Primitive::Shadow(shadow) => self.shadows.push(Shadow { order, ..*shadow }),
            Primitive::Quad(quad) => self.quads.push(Quad { order, ..*quad }),
            Primitive::Path(path) => {
                let mut path = path.clone();
                path.order = order;
                self.paths.push(path);
            }
            Primitive::Underline(underline) => self.underlines.push(Underline {
                order,
                ..*underline
            }),
            Primitive::MonochromeSprite(sprite) => self
                .monochrome_sprites
                .push(MonochromeSprite { order, ..*sprite }),
            Primitive::SubpixelSprite(sprite) => self
                .subpixel_sprites
                .push(SubpixelSprite { order, ..*sprite }),
            Primitive::PolychromeSprite(sprite) => self
                .polychrome_sprites
                .push(PolychromeSprite { order, ..*sprite }),
            Primitive::Surface(surface) => {
                let mut surface = surface.clone();
                surface.order = order;
                self.surfaces.push(surface);
            }
            Primitive::NativeView(native_view) => self.native_views.push(PaintNativeView {
                order,
                ..*native_view
            }),
        }
    }

    pub fn replay(&mut self, range: Range<usize>, prev_scene: &Scene) {
        let mut operations = &prev_scene.paint_operations[range];
        self.paint_operations.reserve(operations.len());
        while let [operation, rest @ ..] = operations {
            match operation {
                PaintOperation::Primitive(primitive) => {
                    // Animation ids index the scene they were inserted into.
                    if let Primitive::MonochromeSprite(sprite) = primitive
                        && let Some(animation) =
                            prev_scene.animations.get(sprite.animation.0 as usize)
                    {
                        self.insert_animated_sprite(*sprite, *animation);
                    } else {
                        self.insert_primitive(primitive.clone());
                    }
                    operations = rest;
                }
                PaintOperation::StartLayer(_) => {
                    match self.try_replay_flat_layer(operations, &prev_scene.animations) {
                        Some(consumed) => operations = &operations[consumed..],
                        None => {
                            self.push_layer();
                            operations = rest;
                        }
                    }
                }
                PaintOperation::EndLayer => {
                    self.pop_layer();
                    operations = rest;
                }
            }
        }
    }

    /// Replays a layer without nested layers in one insertion when it is at
    /// the top level, returning how many operations it consumed.
    ///
    /// `operations` starts at the layer's `StartLayer`.
    fn try_replay_flat_layer(
        &mut self,
        operations: &[PaintOperation],
        prev_animations: &[SpriteAnimation],
    ) -> Option<usize> {
        if !self.layer_stack.is_empty() {
            return None;
        }
        let [PaintOperation::StartLayer(Some(layer_bounds)), body @ ..] = operations else {
            return None;
        };
        // Animated sprites have to be registered with this scene.
        let is_animated = |primitive: &Primitive| {
            matches!(primitive, Primitive::MonochromeSprite(sprite)
                if prev_animations.get(sprite.animation.0 as usize).is_some())
        };
        let end = body.iter().position(|operation| {
            !matches!(operation, PaintOperation::Primitive(primitive) if !is_animated(primitive))
        })?;
        let (primitives, [PaintOperation::EndLayer, ..]) = body.split_at(end) else {
            return None;
        };
        if !primitives.is_empty() {
            let order = self.insert_bounds(
                layer_bounds.bounds,
                layer_bounds.max_kind,
                layer_bounds.max_shared_kind,
            );
            for operation in primitives {
                if let PaintOperation::Primitive(primitive) = operation {
                    self.push_primitive(primitive, order);
                }
            }
        }
        let consumed = end + 2;
        self.paint_operations
            .extend(operations[..consumed].iter().cloned());
        Some(consumed)
    }

    pub fn finish(&mut self) {
        debug_assert!(self.layer_stack.is_empty(), "unbalanced scene layers");
        debug_assert!(
            self.backdrop_filters
                .is_sorted_by_key(|filter| filter.order),
            "backdrop filters are inserted in draw order"
        );
        let keys = &mut Vec::new();
        sort_in_place(&mut self.shadows, keys, |shadow| (shadow.order, 0));
        sort_in_place(&mut self.quads, keys, |quad| (quad.order, 0));
        self.paths.sort_by_key(|path| path.order);
        sort_in_place(&mut self.underlines, keys, |underline| (underline.order, 0));
        sort_in_place(&mut self.monochrome_sprites, keys, |sprite| {
            (sprite.order, sprite.tile.texture_id.index)
        });
        sort_in_place(&mut self.subpixel_sprites, keys, |sprite| {
            (sprite.order, sprite.tile.texture_id.index)
        });
        sort_in_place(&mut self.polychrome_sprites, keys, |sprite| {
            (sprite.order, sprite.tile.texture_id.index)
        });
        self.surfaces.sort_by_key(|surface| surface.order);
        self.native_views
            .sort_by_key(|native_view| native_view.order);
        self.keep_first_painted_native_views();

        // Sorting moved the sprites, so animations learn where theirs ended up.
        if !self.animations.is_empty() {
            for (index, sprite) in self.monochrome_sprites.iter().enumerate() {
                if let Some(animation) = self.animations.get_mut(sprite.animation.0 as usize) {
                    animation.sprite_index = index;
                }
            }
        }
    }

    /// Drops every occurrence of a native view but the one painted first,
    /// because a platform view can only be in one place.
    ///
    /// That is the occurrence whose hitbox takes the view's mouse input. It
    /// isn't always the first in the drawing order, which depends on what each
    /// occurrence overlaps.
    fn keep_first_painted_native_views(&mut self) {
        let native_views = &self.native_views;
        let is_repeated = native_views.iter().enumerate().any(|(index, native_view)| {
            native_views[..index]
                .iter()
                .any(|earlier| earlier.id == native_view.id)
        });
        if !is_repeated {
            return;
        }
        let mut first_painted: Vec<(NativeViewId, HitboxId)> = Vec::new();
        for operation in &self.paint_operations {
            if let PaintOperation::Primitive(Primitive::NativeView(native_view)) = operation
                && !first_painted.iter().any(|(id, _)| *id == native_view.id)
            {
                first_painted.push((native_view.id, native_view.hitbox_id));
            }
        }
        self.native_views
            .retain(|native_view| first_painted.contains(&(native_view.id, native_view.hitbox_id)));
    }

    #[cfg_attr(
        all(
            any(target_os = "linux", target_os = "freebsd"),
            not(any(feature = "x11", feature = "wayland"))
        ),
        allow(dead_code)
    )]
    pub fn batches(&self) -> impl Iterator<Item = PrimitiveBatch> + '_ {
        BatchIterator {
            backdrop_filters_start: 0,
            backdrop_filters_iter: self.backdrop_filters.iter().peekable(),
            shadows_start: 0,
            shadows_iter: self.shadows.iter().peekable(),
            quads_start: 0,
            quads_iter: self.quads.iter().peekable(),
            paths_start: 0,
            paths_iter: self.paths.iter().peekable(),
            underlines_start: 0,
            underlines_iter: self.underlines.iter().peekable(),
            monochrome_sprites_start: 0,
            monochrome_sprites_iter: self.monochrome_sprites.iter().peekable(),
            subpixel_sprites_start: 0,
            subpixel_sprites_iter: self.subpixel_sprites.iter().peekable(),
            polychrome_sprites_start: 0,
            polychrome_sprites_iter: self.polychrome_sprites.iter().peekable(),
            surfaces_start: 0,
            surfaces_iter: self.surfaces.iter().peekable(),
            native_views_start: 0,
            native_views_iter: self.native_views.iter().peekable(),
        }
    }
}

/// Sorts small `(key, index)` pairs instead of the primitives themselves, then moves each
/// primitive into place once. Primitives are large, so a comparison sort that shuffles them
/// directly spends most of its time copying. Ties keep insertion order, as `sort_by_key`
/// does, because the index is part of what is sorted.
fn sort_in_place<T: Copy>(
    primitives: &mut [T],
    keys: &mut Vec<(u64, u32)>,
    key: impl Fn(&T) -> (u32, u32),
) {
    if primitives.is_sorted_by_key(&key) {
        return;
    }
    keys.clear();
    keys.extend(primitives.iter().enumerate().map(|(index, primitive)| {
        let (major, minor) = key(primitive);
        ((major as u64) << 32 | minor as u64, index as u32)
    }));
    keys.sort_unstable();

    // `keys[target].1` is the source index for `target`. Follow each cycle of that
    // permutation, marking visited slots by pointing them at themselves.
    for start in 0..primitives.len() {
        if keys[start].1 as usize == start {
            continue;
        }
        let displaced = primitives[start];
        let mut target = start;
        loop {
            let source = keys[target].1 as usize;
            keys[target].1 = target as u32;
            if source == start {
                primitives[target] = displaced;
                break;
            }
            primitives[target] = primitives[source];
            target = source;
        }
    }
}

/// The depth step between consecutive quads in a frame with `quad_count` quads.
pub fn quad_depth_scale(quad_count: usize) -> f32 {
    let denominator = (quad_count.min((1 << 24) - 1) + 1).next_power_of_two();
    1.0 / denominator as f32
}

/// Maps a quad's index in [`Scene::quads`] to depth, with greater values closer.
pub fn quad_depth(quad_id: u32, scale: f32) -> f32 {
    ((quad_id + 1) as f32 * scale).min(1.0)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Default)]
#[cfg_attr(
    all(
        any(target_os = "linux", target_os = "freebsd"),
        not(any(feature = "x11", feature = "wayland"))
    ),
    allow(dead_code)
)]
pub(crate) enum PrimitiveKind {
    Shadow,
    #[default]
    Quad,
    Path,
    Underline,
    MonochromeSprite,
    SubpixelSprite,
    PolychromeSprite,
    Surface,
    NativeView,
    /// Never stored in the bounds tree: a filter has a draw order of its own.
    BackdropFilter,
}

impl PrimitiveKind {
    /// We guarantee that overlapping primitives are drawn in paint order.
    /// But, to improve GPU draw batching, the renderer sorts primitives that
    /// share a draw order by kind, then by atlas texture, and only then in
    /// paint order. So, a primitive can only share the draw order of the
    /// topmost primitive it overlaps if that primitive's kind is at most the
    /// one returned here. Otherwise, it needs a new draw order.
    fn max_shared_kind(self) -> Self {
        match self {
            Self::MonochromeSprite => Self::Underline,
            Self::SubpixelSprite => Self::MonochromeSprite,
            Self::PolychromeSprite => Self::SubpixelSprite,
            kind @ (Self::Shadow
            | Self::Quad
            | Self::Path
            | Self::Underline
            | Self::Surface
            | Self::NativeView
            | Self::BackdropFilter) => kind,
        }
    }
}

#[derive(Clone)]
pub(crate) enum PaintOperation {
    Primitive(Primitive),
    /// Carries the layer's bounds once it's known to have no nested layers.
    StartLayer(Option<LayerBounds>),
    EndLayer,
}

#[derive(Clone)]
pub(crate) struct LayerBounds {
    bounds: Bounds<ScaledPixels>,
    max_kind: PrimitiveKind,
    max_shared_kind: PrimitiveKind,
}

#[derive(Clone)]
#[expect(missing_docs)]
pub enum Primitive {
    BackdropFilter(BackdropFilter),
    Shadow(Shadow),
    Quad(Quad),
    Path(PaintedPath),
    Underline(Underline),
    MonochromeSprite(MonochromeSprite),
    SubpixelSprite(SubpixelSprite),
    PolychromeSprite(PolychromeSprite),
    Surface(PaintSurface),
    NativeView(PaintNativeView),
}

#[expect(missing_docs)]
impl Primitive {
    pub(crate) fn kind(&self) -> PrimitiveKind {
        match self {
            Primitive::BackdropFilter(_) => PrimitiveKind::BackdropFilter,
            Primitive::Shadow(_) => PrimitiveKind::Shadow,
            Primitive::Quad(_) => PrimitiveKind::Quad,
            Primitive::Path(_) => PrimitiveKind::Path,
            Primitive::Underline(_) => PrimitiveKind::Underline,
            Primitive::MonochromeSprite(_) => PrimitiveKind::MonochromeSprite,
            Primitive::SubpixelSprite(_) => PrimitiveKind::SubpixelSprite,
            Primitive::PolychromeSprite(_) => PrimitiveKind::PolychromeSprite,
            Primitive::Surface(_) => PrimitiveKind::Surface,
            Primitive::NativeView(_) => PrimitiveKind::NativeView,
        }
    }

    pub fn bounds(&self) -> &Bounds<ScaledPixels> {
        match self {
            Primitive::BackdropFilter(filter) => &filter.bounds,
            Primitive::Shadow(shadow) => &shadow.bounds,
            Primitive::Quad(quad) => &quad.bounds,
            Primitive::Path(path) => &path.bounds,
            Primitive::Underline(underline) => &underline.bounds,
            Primitive::MonochromeSprite(sprite) => &sprite.bounds,
            Primitive::SubpixelSprite(sprite) => &sprite.bounds,
            Primitive::PolychromeSprite(sprite) => &sprite.bounds,
            Primitive::Surface(surface) => &surface.bounds,
            Primitive::NativeView(native_view) => &native_view.bounds,
        }
    }

    fn transformation(&self) -> TransformationMatrix {
        match self {
            Primitive::MonochromeSprite(sprite) => sprite.transformation,
            Primitive::SubpixelSprite(sprite) => sprite.transformation,
            Primitive::BackdropFilter(_)
            | Primitive::Shadow(_)
            | Primitive::Quad(_)
            | Primitive::Path(_)
            | Primitive::Underline(_)
            | Primitive::PolychromeSprite(_)
            | Primitive::Surface(_)
            | Primitive::NativeView(_) => TransformationMatrix::unit(),
        }
    }

    fn clipped_bounds(&self) -> Bounds<ScaledPixels> {
        self.transformation()
            .transform_bounds(*self.bounds())
            .intersect(&self.content_mask().bounds)
    }

    pub fn content_mask(&self) -> &ContentMask<ScaledPixels> {
        match self {
            Primitive::BackdropFilter(filter) => &filter.content_mask,
            Primitive::Shadow(shadow) => &shadow.content_mask,
            Primitive::Quad(quad) => &quad.content_mask,
            Primitive::Path(path) => &path.paint.content_mask,
            Primitive::Underline(underline) => &underline.content_mask,
            Primitive::MonochromeSprite(sprite) => &sprite.content_mask,
            Primitive::SubpixelSprite(sprite) => &sprite.content_mask,
            Primitive::PolychromeSprite(sprite) => &sprite.content_mask,
            Primitive::Surface(surface) => &surface.content_mask,
            Primitive::NativeView(native_view) => &native_view.content_mask,
        }
    }
}

#[cfg_attr(
    all(
        any(target_os = "linux", target_os = "freebsd"),
        not(any(feature = "x11", feature = "wayland"))
    ),
    allow(dead_code)
)]
struct BatchIterator<'a> {
    backdrop_filters_start: usize,
    backdrop_filters_iter: Peekable<slice::Iter<'a, BackdropFilter>>,
    shadows_start: usize,
    shadows_iter: Peekable<slice::Iter<'a, Shadow>>,
    quads_start: usize,
    quads_iter: Peekable<slice::Iter<'a, Quad>>,
    paths_start: usize,
    paths_iter: Peekable<slice::Iter<'a, PaintedPath>>,
    underlines_start: usize,
    underlines_iter: Peekable<slice::Iter<'a, Underline>>,
    monochrome_sprites_start: usize,
    monochrome_sprites_iter: Peekable<slice::Iter<'a, MonochromeSprite>>,
    subpixel_sprites_start: usize,
    subpixel_sprites_iter: Peekable<slice::Iter<'a, SubpixelSprite>>,
    polychrome_sprites_start: usize,
    polychrome_sprites_iter: Peekable<slice::Iter<'a, PolychromeSprite>>,
    surfaces_start: usize,
    surfaces_iter: Peekable<slice::Iter<'a, PaintSurface>>,
    native_views_start: usize,
    native_views_iter: Peekable<slice::Iter<'a, PaintNativeView>>,
}

impl<'a> Iterator for BatchIterator<'a> {
    type Item = PrimitiveBatch;

    fn next(&mut self) -> Option<Self::Item> {
        let mut orders_and_kinds = [
            (
                self.backdrop_filters_iter.peek().map(|filter| filter.order),
                PrimitiveKind::BackdropFilter,
            ),
            (
                self.shadows_iter.peek().map(|s| s.order),
                PrimitiveKind::Shadow,
            ),
            (self.quads_iter.peek().map(|q| q.order), PrimitiveKind::Quad),
            (
                self.paths_iter.peek().map(|path| path.order),
                PrimitiveKind::Path,
            ),
            (
                self.underlines_iter.peek().map(|u| u.order),
                PrimitiveKind::Underline,
            ),
            (
                self.monochrome_sprites_iter.peek().map(|s| s.order),
                PrimitiveKind::MonochromeSprite,
            ),
            (
                self.subpixel_sprites_iter.peek().map(|s| s.order),
                PrimitiveKind::SubpixelSprite,
            ),
            (
                self.polychrome_sprites_iter.peek().map(|s| s.order),
                PrimitiveKind::PolychromeSprite,
            ),
            (
                self.surfaces_iter.peek().map(|s| s.order),
                PrimitiveKind::Surface,
            ),
            (
                self.native_views_iter
                    .peek()
                    .map(|native_view| native_view.order),
                PrimitiveKind::NativeView,
            ),
        ];
        orders_and_kinds.sort_by_key(|(order, kind)| (order.unwrap_or(u32::MAX), *kind));

        let first = orders_and_kinds[0];
        let second = orders_and_kinds[1];
        let (batch_kind, max_order_and_kind) = if first.0.is_some() {
            (first.1, (second.0.unwrap_or(u32::MAX), second.1))
        } else {
            return None;
        };

        match batch_kind {
            PrimitiveKind::BackdropFilter => {
                // Each filter reads the output of everything before it, including
                // an adjacent filter, so filters never share a batch.
                let start = self.backdrop_filters_start;
                self.backdrop_filters_iter.next();
                self.backdrop_filters_start = start + 1;
                Some(PrimitiveBatch::BackdropFilters(start..start + 1))
            }
            PrimitiveKind::Shadow => {
                let shadows_start = self.shadows_start;
                let mut shadows_end = shadows_start + 1;
                self.shadows_iter.next();
                while self
                    .shadows_iter
                    .next_if(|shadow| (shadow.order, batch_kind) < max_order_and_kind)
                    .is_some()
                {
                    shadows_end += 1;
                }
                self.shadows_start = shadows_end;
                Some(PrimitiveBatch::Shadows(shadows_start..shadows_end))
            }
            PrimitiveKind::Quad => {
                let quads_start = self.quads_start;
                let mut quads_end = quads_start + 1;
                self.quads_iter.next();
                while self
                    .quads_iter
                    .next_if(|quad| (quad.order, batch_kind) < max_order_and_kind)
                    .is_some()
                {
                    quads_end += 1;
                }
                self.quads_start = quads_end;
                Some(PrimitiveBatch::Quads(quads_start..quads_end))
            }
            PrimitiveKind::Path => {
                let paths_start = self.paths_start;
                let mut paths_end = paths_start + 1;
                self.paths_iter.next();
                while self
                    .paths_iter
                    .next_if(|path| (path.order, batch_kind) < max_order_and_kind)
                    .is_some()
                {
                    paths_end += 1;
                }
                self.paths_start = paths_end;
                Some(PrimitiveBatch::Paths(paths_start..paths_end))
            }
            PrimitiveKind::Underline => {
                let underlines_start = self.underlines_start;
                let mut underlines_end = underlines_start + 1;
                self.underlines_iter.next();
                while self
                    .underlines_iter
                    .next_if(|underline| (underline.order, batch_kind) < max_order_and_kind)
                    .is_some()
                {
                    underlines_end += 1;
                }
                self.underlines_start = underlines_end;
                Some(PrimitiveBatch::Underlines(underlines_start..underlines_end))
            }
            PrimitiveKind::MonochromeSprite => {
                let texture_id = self.monochrome_sprites_iter.peek().unwrap().tile.texture_id;
                let sprites_start = self.monochrome_sprites_start;
                let mut sprites_end = sprites_start + 1;
                self.monochrome_sprites_iter.next();
                while self
                    .monochrome_sprites_iter
                    .next_if(|sprite| {
                        (sprite.order, batch_kind) < max_order_and_kind
                            && sprite.tile.texture_id == texture_id
                    })
                    .is_some()
                {
                    sprites_end += 1;
                }
                self.monochrome_sprites_start = sprites_end;
                Some(PrimitiveBatch::MonochromeSprites {
                    texture_id,
                    range: sprites_start..sprites_end,
                })
            }
            PrimitiveKind::SubpixelSprite => {
                let texture_id = self.subpixel_sprites_iter.peek().unwrap().tile.texture_id;
                let sprites_start = self.subpixel_sprites_start;
                let mut sprites_end = sprites_start + 1;
                self.subpixel_sprites_iter.next();
                while self
                    .subpixel_sprites_iter
                    .next_if(|sprite| {
                        (sprite.order, batch_kind) < max_order_and_kind
                            && sprite.tile.texture_id == texture_id
                    })
                    .is_some()
                {
                    sprites_end += 1;
                }
                self.subpixel_sprites_start = sprites_end;
                Some(PrimitiveBatch::SubpixelSprites {
                    texture_id,
                    range: sprites_start..sprites_end,
                })
            }
            PrimitiveKind::PolychromeSprite => {
                let texture_id = self.polychrome_sprites_iter.peek().unwrap().tile.texture_id;
                let sprites_start = self.polychrome_sprites_start;
                let mut sprites_end = sprites_start + 1;
                self.polychrome_sprites_iter.next();
                while self
                    .polychrome_sprites_iter
                    .next_if(|sprite| {
                        (sprite.order, batch_kind) < max_order_and_kind
                            && sprite.tile.texture_id == texture_id
                    })
                    .is_some()
                {
                    sprites_end += 1;
                }
                self.polychrome_sprites_start = sprites_end;
                Some(PrimitiveBatch::PolychromeSprites {
                    texture_id,
                    range: sprites_start..sprites_end,
                })
            }
            PrimitiveKind::Surface => {
                let surfaces_start = self.surfaces_start;
                let mut surfaces_end = surfaces_start + 1;
                self.surfaces_iter.next();
                while self
                    .surfaces_iter
                    .next_if(|surface| (surface.order, batch_kind) < max_order_and_kind)
                    .is_some()
                {
                    surfaces_end += 1;
                }
                self.surfaces_start = surfaces_end;
                Some(PrimitiveBatch::Surfaces(surfaces_start..surfaces_end))
            }
            PrimitiveKind::NativeView => {
                let native_views_start = self.native_views_start;
                let mut native_views_end = native_views_start + 1;
                self.native_views_iter.next();
                while self
                    .native_views_iter
                    .next_if(|native_view| (native_view.order, batch_kind) < max_order_and_kind)
                    .is_some()
                {
                    native_views_end += 1;
                }
                self.native_views_start = native_views_end;
                Some(PrimitiveBatch::NativeViews(
                    native_views_start..native_views_end,
                ))
            }
        }
    }
}

#[derive(Debug)]
#[cfg_attr(
    all(
        any(target_os = "linux", target_os = "freebsd"),
        not(any(feature = "x11", feature = "wayland"))
    ),
    allow(dead_code)
)]
#[allow(missing_docs)]
pub enum PrimitiveBatch {
    BackdropFilters(Range<usize>),
    Shadows(Range<usize>),
    Quads(Range<usize>),
    Paths(Range<usize>),
    Underlines(Range<usize>),
    MonochromeSprites {
        texture_id: AtlasTextureId,
        range: Range<usize>,
    },
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    SubpixelSprites {
        texture_id: AtlasTextureId,
        range: Range<usize>,
    },
    PolychromeSprites {
        texture_id: AtlasTextureId,
        range: Range<usize>,
    },
    Surfaces(Range<usize>),
    NativeViews(Range<usize>),
}

impl PrimitiveBatch {
    #[expect(missing_docs)]
    pub fn label(&self) -> String {
        match self {
            Self::BackdropFilters(range) => format!("backdrop filters ({})", range.len()),
            Self::Shadows(range) => format!("shadows ({})", range.len()),
            Self::Quads(range) => format!("quads ({})", range.len()),
            Self::Paths(range) => format!("paths ({})", range.len()),
            Self::Underlines(range) => format!("underlines ({})", range.len()),
            Self::MonochromeSprites { texture_id, range } => {
                format!(
                    "monochrome sprites ({}) on atlas {}",
                    range.len(),
                    texture_id.index
                )
            }
            Self::SubpixelSprites { texture_id, range } => {
                format!(
                    "subpixel sprites ({}) on atlas {}",
                    range.len(),
                    texture_id.index
                )
            }
            Self::PolychromeSprites { texture_id, range } => {
                format!(
                    "polychrome sprites ({}) on atlas {}",
                    range.len(),
                    texture_id.index
                )
            }
            Self::Surfaces(range) => format!("surfaces ({})", range.len()),
            Self::NativeViews(range) => format!("native views ({})", range.len()),
        }
    }
}

/// Filters the pixels already painted beneath an element's rounded bounds.
#[derive(Debug, Copy, Clone)]
pub struct BackdropFilter {
    /// Assigned by the scene. Every filter draws after all earlier primitives.
    pub order: DrawOrder,
    /// The element's bounds.
    pub bounds: Bounds<ScaledPixels>,
    /// Clips the filtered output.
    pub content_mask: ContentMask<ScaledPixels>,
    /// Rounds the filtered output.
    pub corner_radii: Corners<ScaledPixels>,
    /// The Gaussian blur sigma. Zero skips the blur.
    pub radius: ScaledPixels,
    /// Interpolates between the original and filtered pixels.
    pub opacity: f32,
    /// Constrains filtered premultiplied color to the range this source-over color admits
    /// without changing alpha. A transparent tone leaves color unchanged.
    pub tone: Rgba,
    /// The maximum filtered alpha. Premultiplied color scales with alpha.
    pub alpha_limit: f32,
}

impl Default for BackdropFilter {
    fn default() -> Self {
        Self {
            order: 0,
            bounds: Bounds::default(),
            content_mask: ContentMask::default(),
            corner_radii: Corners::default(),
            radius: ScaledPixels::default(),
            opacity: 0.0,
            tone: Rgba::default(),
            alpha_limit: 1.0,
        }
    }
}

impl BackdropFilter {
    /// The blur's downsampling factor. A box prefilter is only used once the
    /// Gaussian sigma is wide enough to hide its footprint.
    pub fn blur_downsample(&self) -> u32 {
        // At 2.5 sigma per reduced pixel, aliased box-prefilter energy stays below one 8-bit step.
        const MIN_SIGMA_PER_REDUCED_PIXEL: f32 = 2.5;
        if self.radius.0 >= MIN_SIGMA_PER_REDUCED_PIXEL * 4.0 {
            4
        } else if self.radius.0 >= MIN_SIGMA_PER_REDUCED_PIXEL * 2.0 {
            2
        } else {
            1
        }
    }

    /// The device pixels a renderer must copy to filter this primitive: the clipped output,
    /// expanded by the blur kernel and downsampling footprint when blurring, and clipped to
    /// the viewport. `None` when nothing is visible.
    pub fn snapshot_bounds(&self, viewport: Size<DevicePixels>) -> Option<Bounds<DevicePixels>> {
        let viewport_bounds = Bounds::new(
            point(ScaledPixels(0.0), ScaledPixels(0.0)),
            Size::new(
                ScaledPixels(viewport.width.0 as f32),
                ScaledPixels(viewport.height.0 as f32),
            ),
        );
        let output = self
            .bounds
            .intersect(&self.content_mask.bounds)
            .intersect(&viewport_bounds);
        if output.is_empty() {
            return None;
        }
        let halo = if self.radius.0 > 0.0 {
            (3.0 * self.radius.0).ceil() + 2.0 * self.blur_downsample() as f32
        } else {
            0.0
        };
        let left = (output.origin.x.0 - halo).floor().max(0.0) as i32;
        let top = (output.origin.y.0 - halo).floor().max(0.0) as i32;
        let right = (output.right().0 + halo)
            .ceil()
            .min(viewport.width.0 as f32) as i32;
        let bottom = (output.bottom().0 + halo)
            .ceil()
            .min(viewport.height.0 as f32) as i32;
        Some(Bounds::new(
            point(DevicePixels(left), DevicePixels(top)),
            Size::new(DevicePixels(right - left), DevicePixels(bottom - top)),
        ))
    }
}

impl Scene {
    /// The scratch texture size that fits the snapshot of every backdrop filter in this
    /// scene and the blur target at each filter's downsampling factor.
    /// `None` when no filter is visible.
    pub fn backdrop_scratch_size(
        &self,
        viewport: Size<DevicePixels>,
    ) -> Option<BackdropScratchSize> {
        self.backdrop_filters
            .iter()
            .filter_map(|filter| {
                let snapshot = filter.snapshot_bounds(viewport)?;
                Some(BackdropScratchSize {
                    snapshot: snapshot.size,
                    blur: if filter.radius.0 > 0.0 {
                        downsampled(snapshot.size, filter.blur_downsample())
                    } else {
                        Size::new(DevicePixels(1), DevicePixels(1))
                    },
                })
            })
            .reduce(|required, size| BackdropScratchSize {
                snapshot: required.snapshot.max(&size.snapshot),
                blur: required.blur.max(&size.blur),
            })
    }
}

/// Sizes of the snapshot and each blur scratch texture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackdropScratchSize {
    /// Full-resolution pixels copied from the render target.
    pub snapshot: Size<DevicePixels>,
    /// Pixels in each blur target.
    pub blur: Size<DevicePixels>,
}

/// One render pass of a backdrop filter.
///
/// A blurring filter copies its snapshot into a scratch texture, blurs it horizontally
/// into a texture downsampled by [`BackdropFilter::blur_downsample`], blurs that
/// vertically into a second downsampled texture, and composites the result into the
/// target. A filter without blur composites straight from the snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum BackdropPass {
    /// Reads the snapshot and writes the first downsampled texture.
    Horizontal = 0,
    /// Reads the first downsampled texture and writes the second.
    Vertical = 1,
    /// Reads the blurred or snapshot texture and the snapshot, and writes the target.
    Composite = 2,
}

/// Shader parameters of one backdrop pass. The layout matches the Metal, WGSL uniform,
/// and HLSL constant buffer declarations: `vec2`s start at 8-byte offsets and `vec4`s at
/// 16-byte offsets.
#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub struct BackdropUniforms {
    /// The size of the texture the pass writes.
    pub target_size: [f32; 2],
    /// The size of the texture the pass blurs or composites.
    pub source_size: [f32; 2],
    /// The part of the source texture that holds this filter's pixels.
    pub source_active_size: [f32; 2],
    /// The size of the snapshot texture.
    pub snapshot_size: [f32; 2],
    /// The part of the snapshot texture that holds this filter's pixels.
    pub snapshot_active_size: [f32; 2],
    /// The target position of the snapshot's top-left pixel.
    pub snapshot_origin: [f32; 2],
    /// The element's bounds as origin and size.
    pub bounds: [f32; 4],
    /// The content mask as origin and size.
    pub content_mask: [f32; 4],
    /// Top-left, top-right, bottom-right, and bottom-left radii.
    pub corner_radii: [f32; 4],
    /// The blur sigma in pixels of the pass's target.
    pub sigma: f32,
    /// See [`BackdropFilter::opacity`].
    pub opacity: f32,
    /// A [`BackdropPass`] value.
    pub pass: u32,
    /// See [`BackdropFilter::alpha_limit`].
    pub alpha_limit: f32,
    /// The source pixels represented by each horizontal-pass target pixel.
    pub downsample_factor: f32,
    /// Explicit padding before `tone` in all shader layouts.
    pub padding: [f32; 3],
    /// See [`BackdropFilter::tone`].
    pub tone: [f32; 4],
}

const _: () = assert!(size_of::<BackdropUniforms>() == 144);

impl BackdropFilter {
    /// The passes that render this filter, in order.
    pub fn passes(&self) -> &'static [BackdropPass] {
        if self.radius.0 > 0.0 {
            &[
                BackdropPass::Horizontal,
                BackdropPass::Vertical,
                BackdropPass::Composite,
            ]
        } else {
            &[BackdropPass::Composite]
        }
    }

    /// The pixels `pass` writes, in the coordinates of its target. `snapshot` is this
    /// filter's [`Self::snapshot_bounds`]. `None` when the pass writes nothing.
    pub fn pass_scissor(
        &self,
        pass: BackdropPass,
        snapshot: Bounds<DevicePixels>,
        viewport: Size<DevicePixels>,
    ) -> Option<Bounds<DevicePixels>> {
        let bounds = match pass {
            BackdropPass::Horizontal | BackdropPass::Vertical => Bounds::new(
                point(DevicePixels(0), DevicePixels(0)),
                downsampled(snapshot.size, self.blur_downsample()),
            ),
            BackdropPass::Composite => {
                let output = self.bounds.intersect(&self.content_mask.bounds);
                let clamp = |value: f32, max: i32| value.clamp(0.0, max as f32) as i32;
                let left = clamp(output.origin.x.0.floor(), viewport.width.0);
                let top = clamp(output.origin.y.0.floor(), viewport.height.0);
                let right = clamp(output.right().0.ceil(), viewport.width.0).max(left);
                let bottom = clamp(output.bottom().0.ceil(), viewport.height.0).max(top);
                Bounds::from_corners(
                    point(DevicePixels(left), DevicePixels(top)),
                    point(DevicePixels(right), DevicePixels(bottom)),
                )
            }
        };
        (bounds.size.width.0 > 0 && bounds.size.height.0 > 0).then_some(bounds)
    }

    /// The uniforms of `pass`. `snapshot` is this filter's [`Self::snapshot_bounds`] and
    /// `scratch_size` comes from [`Scene::backdrop_scratch_size`].
    pub fn uniforms(
        &self,
        pass: BackdropPass,
        snapshot: Bounds<DevicePixels>,
        scratch_size: BackdropScratchSize,
        viewport: Size<DevicePixels>,
    ) -> BackdropUniforms {
        let size = |size: Size<DevicePixels>| [size.width.0 as f32, size.height.0 as f32];
        let downsample_factor = self.blur_downsample();
        let active_blur = downsampled(snapshot.size, downsample_factor);
        let (target_size, source_size, source_active_size) = match pass {
            BackdropPass::Horizontal => (scratch_size.blur, scratch_size.snapshot, snapshot.size),
            BackdropPass::Vertical => (scratch_size.blur, scratch_size.blur, active_blur),
            BackdropPass::Composite if self.radius.0 > 0.0 => {
                (viewport, scratch_size.blur, active_blur)
            }
            BackdropPass::Composite => (viewport, scratch_size.snapshot, snapshot.size),
        };
        let sigma = match pass {
            BackdropPass::Horizontal | BackdropPass::Vertical => {
                let factor = downsample_factor as f32;
                (self.radius.0.powi(2) - (factor.powi(2) - 1.) / 12.).sqrt() / factor
            }
            BackdropPass::Composite => 0.0,
        };
        let bounds = |bounds: Bounds<ScaledPixels>| {
            [
                bounds.origin.x.0,
                bounds.origin.y.0,
                bounds.size.width.0,
                bounds.size.height.0,
            ]
        };
        BackdropUniforms {
            target_size: size(target_size),
            source_size: size(source_size),
            source_active_size: size(source_active_size),
            snapshot_size: size(scratch_size.snapshot),
            snapshot_active_size: size(snapshot.size),
            snapshot_origin: [snapshot.origin.x.0 as f32, snapshot.origin.y.0 as f32],
            bounds: bounds(self.bounds),
            content_mask: bounds(self.content_mask.bounds),
            corner_radii: [
                self.corner_radii.top_left.0,
                self.corner_radii.top_right.0,
                self.corner_radii.bottom_right.0,
                self.corner_radii.bottom_left.0,
            ],
            sigma,
            opacity: self.opacity,
            pass: pass as u32,
            alpha_limit: self.alpha_limit,
            downsample_factor: downsample_factor as f32,
            padding: [0.0; 3],
            tone: [self.tone.r, self.tone.g, self.tone.b, self.tone.a],
        }
    }
}

fn downsampled(size: Size<DevicePixels>, factor: u32) -> Size<DevicePixels> {
    let divide =
        |value: DevicePixels| DevicePixels(value.0.max(0).cast_unsigned().div_ceil(factor) as i32);
    Size {
        width: divide(size.width),
        height: divide(size.height),
    }
}

impl From<BackdropFilter> for Primitive {
    fn from(filter: BackdropFilter) -> Self {
        Primitive::BackdropFilter(filter)
    }
}

#[derive(Default, Debug, Copy, Clone)]
#[repr(C)]
#[expect(missing_docs)]
pub struct Quad {
    pub order: DrawOrder,
    pub border_style: BorderStyle,
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub background: Background,
    pub border_color: Hsla,
    pub corner_radii: Corners<ScaledPixels>,
    pub border_widths: Edges<ScaledPixels>,
}

impl From<Quad> for Primitive {
    fn from(quad: Quad) -> Self {
        Primitive::Quad(quad)
    }
}

#[derive(Debug, Copy, Clone)]
#[repr(C)]
#[expect(missing_docs)]
pub struct Underline {
    pub order: DrawOrder,
    /// The requested thickness in device pixels, before `thickness` is rounded to whole device
    /// pixels. A wavy underline's period and amplitude scale with it, so the wave keeps its
    /// logical size at every scale factor.
    pub wave_thickness: ScaledPixels,
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub color: Hsla,
    pub thickness: ScaledPixels,
    pub wavy: PaddedBool32,
}

impl From<Underline> for Primitive {
    fn from(underline: Underline) -> Self {
        Primitive::Underline(underline)
    }
}

#[derive(Debug, Copy, Clone)]
#[repr(C)]
#[expect(missing_docs)]
pub struct Shadow {
    pub order: DrawOrder,
    pub blur_radius: ScaledPixels,
    pub bounds: Bounds<ScaledPixels>,
    pub corner_radii: Corners<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub color: Hsla,
    pub shape_bounds: Bounds<ScaledPixels>,
    pub shape_corner_radii: Corners<ScaledPixels>,
    pub inset: PaddedBool32,
    /// Clips a drop shadow out of `element_bounds` and `element_corner_radii`, so a
    /// translucent element does not show its own shadow. Inset shadows ignore it.
    pub outside_only: PaddedBool32,
    pub element_bounds: Bounds<ScaledPixels>,
    pub element_corner_radii: Corners<ScaledPixels>,
}

impl From<Shadow> for Primitive {
    fn from(shadow: Shadow) -> Self {
        Primitive::Shadow(shadow)
    }
}

/// A [`ClientFrame`] in the device pixels of a frame.
///
/// Renderers apply it after every primitive: they multiply the target by the coverage of the
/// rounded `bounds`, clearing the pixels outside the window's shape, and then draw `shadows`.
#[derive(Clone, Debug)]
pub struct ScaledClientFrame {
    /// The window's shape.
    pub bounds: Bounds<ScaledPixels>,
    /// Rounds the shape. Corners with a tiled edge are square.
    pub corner_radii: Corners<ScaledPixels>,
    /// Drop shadows clipped out of the shape.
    pub shadows: Vec<Shadow>,
}

impl ScaledClientFrame {
    /// Scales `frame` for a viewport of `viewport_size`. `None` when the frame changes no
    /// pixel, because the shape covers the viewport with square corners.
    pub fn new(
        frame: &ClientFrame,
        viewport_size: Size<Pixels>,
        scale_factor: f32,
    ) -> Option<Self> {
        let tiling = frame.tiling;
        let inset = |tiled: bool| {
            if tiled {
                0.0
            } else {
                (frame.inset.0 * scale_factor).round().max(0.0)
            }
        };
        let width = viewport_size.width.0 * scale_factor;
        let height = viewport_size.height.0 * scale_factor;
        let left = inset(tiling.left).min(width);
        let top = inset(tiling.top).min(height);
        let right = (width - inset(tiling.right)).max(left);
        let bottom = (height - inset(tiling.bottom)).max(top);
        let bounds = Bounds::from_corners(
            point(ScaledPixels(left), ScaledPixels(top)),
            point(ScaledPixels(right), ScaledPixels(bottom)),
        );

        let radius = (frame.corner_radius.0 * scale_factor)
            .min((right - left).min(bottom - top) / 2.0)
            .max(0.0);
        let corner = |first_tiled: bool, second_tiled: bool| {
            ScaledPixels(if first_tiled || second_tiled {
                0.0
            } else {
                radius
            })
        };
        let corner_radii = Corners {
            top_left: corner(tiling.top, tiling.left),
            top_right: corner(tiling.top, tiling.right),
            bottom_right: corner(tiling.bottom, tiling.right),
            bottom_left: corner(tiling.bottom, tiling.left),
        };

        let covers_viewport = left == 0.0 && top == 0.0 && right == width && bottom == height;
        let square = corner_radii == Corners::default();
        if covers_viewport && square {
            return None;
        }

        let viewport = ContentMask {
            bounds: Bounds::new(
                point(ScaledPixels(0.0), ScaledPixels(0.0)),
                Size::new(ScaledPixels(width), ScaledPixels(height)),
            ),
        };
        let shadows = frame
            .shadows
            .iter()
            .filter(|shadow| !shadow.inset)
            .map(|shadow| {
                let blur_radius = shadow.blur_radius.scale(scale_factor);
                let shape_bounds = (bounds + shadow.offset.scale(scale_factor))
                    .dilate(shadow.spread_radius.scale(scale_factor));
                Shadow {
                    order: 0,
                    blur_radius,
                    // Leave room for the tail of the blur, as window drop shadows do.
                    bounds: shape_bounds.dilate(blur_radius * 3.),
                    corner_radii: Corners::default(),
                    content_mask: viewport,
                    color: shadow.color,
                    shape_bounds,
                    shape_corner_radii: corner_radii,
                    inset: false.into(),
                    outside_only: true.into(),
                    element_bounds: bounds,
                    element_corner_radii: corner_radii,
                }
            })
            .collect();

        Some(Self {
            bounds,
            corner_radii,
            shadows,
        })
    }
}

/// The style of a border.
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[repr(C)]
pub enum BorderStyle {
    /// A solid border.
    #[default]
    Solid = 0,
    /// A dashed border.
    Dashed = 1,
}

/// A data type representing a 2 dimensional transformation that can be applied to an element.
#[derive(Debug, Clone, Copy, PartialEq)]
#[repr(C)]
pub struct TransformationMatrix {
    /// 2x2 matrix containing rotation and scale,
    /// stored row-major
    pub rotation_scale: [[f32; 2]; 2],
    /// translation vector
    pub translation: [f32; 2],
}

impl Eq for TransformationMatrix {}

impl TransformationMatrix {
    /// The unit matrix, has no effect.
    pub fn unit() -> Self {
        Self {
            rotation_scale: [[1.0, 0.0], [0.0, 1.0]],
            translation: [0.0, 0.0],
        }
    }

    /// Move the origin by a given point
    pub fn translate(self, point: Point<ScaledPixels>) -> Self {
        self.compose(Self {
            rotation_scale: [[1.0, 0.0], [0.0, 1.0]],
            translation: [point.x.0, point.y.0],
        })
    }

    /// Clockwise rotation in radians around the origin
    pub fn rotate(self, angle: Radians) -> Self {
        self.compose(Self {
            rotation_scale: [
                [angle.0.cos(), -angle.0.sin()],
                [angle.0.sin(), angle.0.cos()],
            ],
            translation: [0.0, 0.0],
        })
    }

    /// Scale around the origin
    pub fn scale(self, size: Size<f32>) -> Self {
        self.compose(Self {
            rotation_scale: [[size.width, 0.0], [0.0, size.height]],
            translation: [0.0, 0.0],
        })
    }

    /// Perform matrix multiplication with another transformation
    /// to produce a new transformation that is the result of
    /// applying both transformations: first, `other`, then `self`.
    #[inline]
    pub fn compose(self, other: TransformationMatrix) -> TransformationMatrix {
        if other == Self::unit() {
            return self;
        }
        // Perform matrix multiplication
        TransformationMatrix {
            rotation_scale: [
                [
                    self.rotation_scale[0][0] * other.rotation_scale[0][0]
                        + self.rotation_scale[0][1] * other.rotation_scale[1][0],
                    self.rotation_scale[0][0] * other.rotation_scale[0][1]
                        + self.rotation_scale[0][1] * other.rotation_scale[1][1],
                ],
                [
                    self.rotation_scale[1][0] * other.rotation_scale[0][0]
                        + self.rotation_scale[1][1] * other.rotation_scale[1][0],
                    self.rotation_scale[1][0] * other.rotation_scale[0][1]
                        + self.rotation_scale[1][1] * other.rotation_scale[1][1],
                ],
            ],
            translation: [
                self.translation[0]
                    + self.rotation_scale[0][0] * other.translation[0]
                    + self.rotation_scale[0][1] * other.translation[1],
                self.translation[1]
                    + self.rotation_scale[1][0] * other.translation[0]
                    + self.rotation_scale[1][1] * other.translation[1],
            ],
        }
    }

    /// The smallest bounds that contain `bounds` once it is transformed.
    pub(crate) fn transform_bounds(&self, bounds: Bounds<ScaledPixels>) -> Bounds<ScaledPixels> {
        if *self == Self::unit() {
            return bounds;
        }
        let [[xx, xy], [yx, yy]] = self.rotation_scale;
        let [translate_x, translate_y] = self.translation;
        let corners = [
            bounds.origin,
            bounds.top_right(),
            bounds.bottom_left(),
            bounds.bottom_right(),
        ]
        .map(|corner| {
            Point::new(
                ScaledPixels(xx * corner.x.0 + xy * corner.y.0 + translate_x),
                ScaledPixels(yx * corner.x.0 + yy * corner.y.0 + translate_y),
            )
        });
        let [first, rest @ ..] = corners;
        let top_left = rest.iter().fold(first, |min, corner| min.min(corner));
        let bottom_right = rest.iter().fold(first, |max, corner| max.max(corner));
        Bounds::from_corners(top_left, bottom_right)
    }

    /// Apply transformation to a point, mainly useful for debugging
    pub fn apply(&self, point: Point<Pixels>) -> Point<Pixels> {
        let input = [point.x.0, point.y.0];
        let mut output = self.translation;
        for (i, output_cell) in output.iter_mut().enumerate() {
            for (k, input_cell) in input.iter().enumerate() {
                *output_cell += self.rotation_scale[i][k] * *input_cell;
            }
        }
        Point::new(output[0].into(), output[1].into())
    }
}

impl Default for TransformationMatrix {
    fn default() -> Self {
        Self::unit()
    }
}

#[derive(Copy, Clone, Debug)]
#[repr(C)]
#[expect(missing_docs)]
pub struct MonochromeSprite {
    pub order: DrawOrder,
    pub animation: SpriteAnimationId,
    pub tile: AtlasTile,
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub color: Hsla,
    pub transformation: TransformationMatrix,
}

/// Refers to an animation of the scene a sprite is inserted into.
///
/// A single `u32` so it fits the sprite's existing padding and leaves the
/// instance layout unchanged on every backend; renderers ignore it.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(transparent)]
pub struct SpriteAnimationId(u32);

impl SpriteAnimationId {
    /// No animation.
    pub const NONE: Self = Self(u32::MAX);
}

impl Default for SpriteAnimationId {
    fn default() -> Self {
        Self::NONE
    }
}

/// A [`TimedTransformation`] the window applies to a sprite right before
/// every present, so the scene can be presented again without being redrawn.
#[derive(Copy, Clone, Debug)]
pub(crate) struct SpriteAnimation {
    transformation: TimedTransformation,
    center: Point<Pixels>,
    scale_factor: f32,
    base_color: Hsla,
    sprite_index: usize,
}

impl SpriteAnimation {
    pub(crate) fn new(
        transformation: TimedTransformation,
        center: Point<Pixels>,
        scale_factor: f32,
    ) -> Self {
        Self {
            transformation,
            center,
            scale_factor,
            base_color: Hsla::default(),
            sprite_index: usize::MAX,
        }
    }
}

impl From<MonochromeSprite> for Primitive {
    fn from(sprite: MonochromeSprite) -> Self {
        Primitive::MonochromeSprite(sprite)
    }
}

#[derive(Copy, Clone, Debug)]
#[repr(C)]
#[expect(missing_docs)]
pub struct SubpixelSprite {
    pub order: DrawOrder,
    pub pad: u32, // align to 8 bytes
    pub tile: AtlasTile,
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub color: Hsla,
    pub transformation: TransformationMatrix,
}

impl From<SubpixelSprite> for Primitive {
    fn from(sprite: SubpixelSprite) -> Self {
        Primitive::SubpixelSprite(sprite)
    }
}

#[derive(Copy, Clone, Debug)]
#[repr(C)]
#[expect(missing_docs)]
pub struct PolychromeSprite {
    pub order: DrawOrder,
    pub pad: u32,
    pub tile: AtlasTile,
    pub grayscale: PaddedBool32,
    pub opacity: f32,
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub corner_radii: Corners<ScaledPixels>,
}

impl From<PolychromeSprite> for Primitive {
    fn from(sprite: PolychromeSprite) -> Self {
        Primitive::PolychromeSprite(sprite)
    }
}

#[derive(Clone, Debug)]
#[allow(missing_docs)]
pub struct PaintSurface {
    pub order: DrawOrder,
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    pub image_buffer: objc2_core_foundation::CFRetained<objc2_core_video::CVPixelBuffer>,
}

impl From<PaintSurface> for Primitive {
    fn from(surface: PaintSurface) -> Self {
        Primitive::Surface(surface)
    }
}

/// Where a platform view shows through the scene.
///
/// The view sits beneath the window's rendered content, so the renderer
/// erases everything painted earlier within these bounds, and everything
/// painted later covers the view. The view is therefore treated as opaque.
#[derive(Clone, Copy, Debug)]
pub struct PaintNativeView {
    /// The view's position among the scene's other primitives.
    pub order: DrawOrder,
    /// The view these bounds belong to.
    pub id: NativeViewId,
    /// The hitbox that decides whether a mouse position reaches the view.
    pub hitbox_id: HitboxId,
    /// Where the view is laid out, before clipping.
    pub bounds: Bounds<ScaledPixels>,
    /// The clip applied to the view.
    pub content_mask: ContentMask<ScaledPixels>,
    /// The color to show where the view has not caught up with these bounds,
    /// or a transparent color for none.
    pub background: Hsla,
}

impl From<PaintNativeView> for Primitive {
    fn from(native_view: PaintNativeView) -> Self {
        Primitive::NativeView(native_view)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(C)]
#[expect(missing_docs)]
pub struct PathCurve {
    pub p0: Point<f32>,
    pub p1: Point<f32>,
    pub a: Point<f32>,
    pub b: Point<f32>,
    pub sign: f32,
    pub pad: u32, // align to 8 bytes
}

#[derive(Clone, Copy, Debug)]
#[repr(C)]
#[expect(missing_docs)]
pub struct PathPaint {
    /// The path's bounds, in device pixels.
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub color: Background,
    pub even_odd: PaddedBool32,
    pub pad: u32, // align to 8 bytes
}

#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(C)]
#[expect(missing_docs)]
pub struct PathTile {
    pub paint: u32,
    pub curve_start: u32,
    pub curve_count: u32,
    pub backdrop: i32,
    pub top_left: Point<f32>,
    pub bottom_right: Point<f32>,
    pub reference: Point<f32>,
    pub curves_top_left: Point<f32>,
    pub curves_bottom_right: Point<f32>,
}

#[derive(Clone, Debug)]
#[expect(missing_docs)]
pub struct PaintedPath {
    order: DrawOrder,
    bounds: Bounds<ScaledPixels>,
    tiles: Rc<PathTiles>,
    paint: PathPaint,
}

#[expect(missing_docs)]
impl PaintedPath {
    /// Bins `path` into tiles, to be filled with `color` within `content_mask`.
    pub fn new(
        path: Path,
        scale_factor: f32,
        content_mask: ContentMask<Pixels>,
        color: Background,
    ) -> Self {
        let content_mask = content_mask.scale(scale_factor);
        let mut tiles = path.bin(scale_factor);
        tiles.retain_visible(content_mask.bounds);
        let paint = PathPaint {
            bounds: tiles.bounds(),
            content_mask,
            color,
            even_odd: path.even_odd().into(),
            pad: 0,
        };
        Self {
            order: 0,
            bounds: tiles.painted_bounds(),
            tiles: Rc::new(tiles),
            paint,
        }
    }

    pub fn tile_count(&self) -> usize {
        self.tiles.tiles().len()
    }

    pub fn append_to(
        &self,
        paints: &mut Vec<PathPaint>,
        curves: &mut Vec<PathCurve>,
        tiles: &mut Vec<PathTile>,
    ) {
        let paint_index = paints.len() as u32;
        let curve_start = curves.len() as u32;
        paints.push(self.paint);
        curves.extend_from_slice(self.tiles.curves());
        tiles.extend(self.tiles.tiles().iter().map(|tile| PathTile {
            paint: paint_index,
            curve_start: curve_start + tile.curve_start,
            ..*tile
        }));
    }
}

impl From<PaintedPath> for Primitive {
    fn from(path: PaintedPath) -> Self {
        Primitive::Path(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BoxShadow, Tiling, bounds, point, size};

    fn test_bounds(x: f32, y: f32, width: f32, height: f32) -> Bounds<ScaledPixels> {
        bounds(
            point(ScaledPixels(x), ScaledPixels(y)),
            size(ScaledPixels(width), ScaledPixels(height)),
        )
    }

    fn square(x: f32) -> Bounds<ScaledPixels> {
        Bounds {
            origin: point(ScaledPixels(x), ScaledPixels(0.)),
            size: size(ScaledPixels(10.), ScaledPixels(10.)),
        }
    }

    fn quad(x: f32) -> Quad {
        Quad {
            bounds: square(x),
            content_mask: ContentMask { bounds: square(x) },
            ..Default::default()
        }
    }

    fn underline(x: f32) -> Underline {
        Underline {
            order: 0,
            wave_thickness: ScaledPixels(1.),
            bounds: square(x),
            content_mask: ContentMask { bounds: square(x) },
            color: Hsla::default(),
            thickness: ScaledPixels(1.),
            wavy: false.into(),
        }
    }

    fn batch_labels(scene: &mut Scene) -> Vec<String> {
        scene.finish();
        scene.batches().map(|batch| batch.label()).collect()
    }

    /// Whether each layer, in paint order, recorded its bounds for replay.
    fn recorded_layer_bounds(scene: &Scene) -> Vec<bool> {
        scene
            .paint_operations
            .iter()
            .filter_map(|operation| match operation {
                PaintOperation::StartLayer(bounds) => Some(bounds.is_some()),
                PaintOperation::Primitive(_) | PaintOperation::EndLayer => None,
            })
            .collect()
    }

    fn draw_orders(scene: &Scene) -> [Vec<DrawOrder>; 3] {
        [
            scene.quads.iter().map(|quad| quad.order).collect(),
            scene
                .underlines
                .iter()
                .map(|underline| underline.order)
                .collect(),
            scene.native_views.iter().map(|view| view.order).collect(),
        ]
    }

    #[test]
    fn a_native_view_in_a_layer_is_covered_by_what_the_layer_paints_after_it() {
        let mut scene = Scene::default();
        scene.push_layer();
        scene.insert_primitive(quad(0.));
        scene.insert_primitive(PaintNativeView {
            order: 0,
            id: NativeViewId::for_test(1),
            hitbox_id: HitboxId::placeholder(),
            bounds: square(0.),
            content_mask: ContentMask { bounds: square(0.) },
            background: Hsla::default(),
        });
        scene.insert_primitive(quad(0.));
        // A quad beside the view shares nothing with it, so it isn't held back.
        scene.insert_primitive(quad(20.));
        scene.pop_layer();
        assert_eq!(
            batch_labels(&mut scene),
            ["quads (1)", "native views (1)", "quads (2)"]
        );
    }

    #[test]
    fn a_native_view_painted_twice_is_kept_where_it_was_painted_first() {
        let native_view = |hitbox_id: HitboxId, x: f32| PaintNativeView {
            order: 0,
            id: NativeViewId::for_test(1),
            hitbox_id,
            bounds: square(x),
            content_mask: ContentMask { bounds: square(x) },
            background: Hsla::default(),
        };
        let first_hitbox = HitboxId::placeholder();
        let second_hitbox = first_hitbox.next();
        let mut scene = Scene::default();
        // The quad can't be drawn with the underline it covers, so the first
        // occurrence, painted over both, is drawn after the second, which
        // overlaps nothing.
        scene.insert_primitive(underline(0.));
        scene.insert_primitive(quad(0.));
        scene.insert_primitive(native_view(first_hitbox, 0.));
        scene.insert_primitive(native_view(second_hitbox, 20.));
        scene.finish();

        let shown = scene
            .native_views
            .iter()
            .map(|native_view| native_view.bounds)
            .collect::<Vec<_>>();
        assert_eq!(shown, [square(0.)]);
    }

    #[test]
    fn layers_are_drawn_in_paint_order() {
        // A quad painted after a layer goes above it.
        let mut scene = Scene::default();
        scene.insert_primitive(quad(0.));
        scene.push_layer();
        scene.insert_primitive(underline(0.));
        scene.insert_primitive(underline(5.));
        scene.pop_layer();
        scene.insert_primitive(quad(5.));
        assert_eq!(
            batch_labels(&mut scene),
            ["quads (1)", "underlines (2)", "quads (1)"]
        );

        // A layer goes above the layer painted before it.
        let mut scene = Scene::default();
        scene.push_layer();
        scene.insert_primitive(underline(0.));
        scene.pop_layer();
        scene.push_layer();
        scene.insert_primitive(quad(5.));
        scene.pop_layer();
        assert_eq!(batch_labels(&mut scene), ["underlines (1)", "quads (1)"]);
    }

    #[test]
    fn nested_layers_are_drawn_above_their_parents() {
        // A layer has one draw order, so what it paints after a nested layer
        // still goes below that layer.
        let mut scene = Scene::default();
        scene.push_layer();
        scene.insert_primitive(underline(0.));
        scene.push_layer();
        scene.insert_primitive(quad(5.));
        scene.pop_layer();
        scene.insert_primitive(underline(5.));
        scene.pop_layer();
        assert_eq!(batch_labels(&mut scene), ["underlines (2)", "quads (1)"]);

        // The same holds when the nested layer shares its parent's order.
        let mut scene = Scene::default();
        scene.push_layer();
        scene.insert_primitive(quad(0.));
        scene.push_layer();
        scene.insert_primitive(quad(5.));
        scene.pop_layer();
        scene.insert_primitive(quad(8.));
        scene.pop_layer();
        assert_eq!(batch_labels(&mut scene), ["quads (3)"]);
        assert_eq!(
            scene
                .quads
                .iter()
                .map(|quad| quad.bounds)
                .collect::<Vec<_>>(),
            [square(0.), square(8.), square(5.)]
        );

        // A layer goes above the layers nested in the layer before it.
        let mut scene = Scene::default();
        scene.push_layer();
        scene.push_layer();
        scene.insert_primitive(underline(0.));
        scene.pop_layer();
        scene.pop_layer();
        scene.push_layer();
        scene.insert_primitive(quad(5.));
        scene.pop_layer();
        assert_eq!(batch_labels(&mut scene), ["underlines (1)", "quads (1)"]);
    }

    #[test]
    fn replayed_layers_preserve_batching_across_frames() {
        let mut first = Scene::default();
        first.insert_primitive(quad(0.));
        // Flat layer (fast path on replay).
        first.push_layer();
        first.insert_primitive(underline(0.));
        first.insert_primitive(underline(5.));
        first.pop_layer();
        // Empty layer.
        first.push_layer();
        first.pop_layer();
        // Nested layer (fallback path on replay).
        first.push_layer();
        first.insert_primitive(underline(0.));
        first.push_layer();
        first.insert_primitive(quad(5.));
        first.pop_layer();
        first.insert_primitive(underline(5.));
        first.pop_layer();
        // Layer with a native view (fallback path on replay).
        first.push_layer();
        first.insert_primitive(quad(0.));
        first.insert_primitive(PaintNativeView {
            order: 0,
            id: NativeViewId::for_test(1),
            hitbox_id: HitboxId::placeholder(),
            bounds: square(0.),
            content_mask: ContentMask { bounds: square(0.) },
            background: Hsla::default(),
        });
        first.insert_primitive(quad(0.));
        first.pop_layer();

        // Only layers without nested layers or native views record their
        // bounds, which is what lets replay take the fast path.
        let flat_layers = [true, false, false, true, false];
        assert_eq!(recorded_layer_bounds(&first), flat_layers);

        let expected = batch_labels(&mut first);

        // Replay twice in a row to verify repeated replays preserve batching.
        let mut second = Scene::default();
        second.replay(0..first.len(), &first);
        assert_eq!(recorded_layer_bounds(&second), flat_layers);
        assert_eq!(batch_labels(&mut second), expected);
        assert_eq!(draw_orders(&second), draw_orders(&first));

        let mut third = Scene::default();
        third.replay(0..second.len(), &second);
        assert_eq!(recorded_layer_bounds(&third), flat_layers);
        assert_eq!(batch_labels(&mut third), expected);
        assert_eq!(draw_orders(&third), draw_orders(&first));

        // Replaying a flat layer inside an already-open layer falls back cleanly.
        let mut nested = Scene::default();
        nested.push_layer();
        nested.replay(0..first.len(), &first);
        nested.pop_layer();
        nested.finish();
        assert_eq!(nested.quads.len(), first.quads.len());
        assert_eq!(nested.underlines.len(), first.underlines.len());
        assert_eq!(nested.native_views.len(), first.native_views.len());
    }

    #[test]
    fn client_frame_insets_and_rounds_untiled_edges() {
        let frame = ClientFrame {
            inset: crate::px(10.0),
            corner_radius: crate::px(8.0),
            tiling: Tiling::default(),
            shadows: smallvec::smallvec![
                BoxShadow::new(crate::px(0.0), crate::px(2.0), crate::black())
                    .blur_radius(crate::px(6.0))
                    .spread_radius(crate::px(1.0)),
            ],
        };
        let scaled =
            ScaledClientFrame::new(&frame, size(crate::px(200.0), crate::px(100.0)), 2.0).unwrap();

        assert_eq!(scaled.bounds, test_bounds(20.0, 20.0, 360.0, 160.0));
        assert_eq!(scaled.corner_radii, Corners::all(ScaledPixels(16.0)));
        let [shadow] = scaled.shadows.as_slice() else {
            panic!("expected one shadow");
        };
        assert_eq!(shadow.shape_bounds, test_bounds(18.0, 22.0, 364.0, 164.0));
        assert_eq!(shadow.shape_corner_radii, scaled.corner_radii);
        assert_eq!(shadow.bounds, test_bounds(-18.0, -14.0, 436.0, 236.0));
        assert_eq!(shadow.blur_radius, ScaledPixels(12.0));
        assert_eq!(shadow.element_bounds, scaled.bounds);
        assert!(shadow.outside_only.as_bool());
        assert_eq!(
            shadow.content_mask.bounds,
            test_bounds(0.0, 0.0, 400.0, 200.0)
        );
    }

    #[test]
    fn client_frame_squares_corners_on_tiled_edges() {
        let frame = ClientFrame {
            inset: crate::px(10.0),
            corner_radius: crate::px(8.0),
            tiling: Tiling {
                left: true,
                ..Tiling::default()
            },
            shadows: smallvec::smallvec![
                BoxShadow::new(crate::px(0.0), crate::px(0.0), crate::black()).inset(),
            ],
        };
        let scaled =
            ScaledClientFrame::new(&frame, size(crate::px(200.0), crate::px(100.0)), 1.0).unwrap();

        assert_eq!(scaled.bounds, test_bounds(0.0, 10.0, 190.0, 80.0));
        assert_eq!(
            scaled.corner_radii,
            Corners {
                top_left: ScaledPixels(0.0),
                top_right: ScaledPixels(8.0),
                bottom_right: ScaledPixels(8.0),
                bottom_left: ScaledPixels(0.0),
            }
        );
        assert!(scaled.shadows.is_empty(), "inset shadows are ignored");
    }

    #[test]
    fn client_frame_that_changes_no_pixel_is_skipped() {
        let viewport = size(crate::px(200.0), crate::px(100.0));
        let tiled = ClientFrame {
            inset: crate::px(10.0),
            corner_radius: crate::px(8.0),
            tiling: Tiling::tiled(),
            shadows: Default::default(),
        };
        assert!(ScaledClientFrame::new(&tiled, viewport, 1.0).is_none());
        assert!(ScaledClientFrame::new(&ClientFrame::default(), viewport, 1.0).is_none());
    }

    #[test]
    fn client_frame_clamps_radius_to_the_shape() {
        let frame = ClientFrame {
            inset: crate::px(0.0),
            corner_radius: crate::px(80.0),
            ..ClientFrame::default()
        };
        let scaled =
            ScaledClientFrame::new(&frame, size(crate::px(200.0), crate::px(100.0)), 1.0).unwrap();
        assert_eq!(scaled.corner_radii, Corners::all(ScaledPixels(50.0)));
    }
}

#[cfg(test)]
mod backdrop_tests {
    use super::*;
    use crate::{bounds, size};

    fn test_bounds(x: f32, y: f32, width: f32, height: f32) -> Bounds<ScaledPixels> {
        bounds(
            point(ScaledPixels(x), ScaledPixels(y)),
            size(ScaledPixels(width), ScaledPixels(height)),
        )
    }

    fn test_quad(bounds: Bounds<ScaledPixels>) -> Quad {
        Quad {
            bounds,
            content_mask: ContentMask { bounds },
            ..Default::default()
        }
    }

    fn test_shadow(bounds: Bounds<ScaledPixels>) -> Shadow {
        Shadow {
            order: 0,
            blur_radius: ScaledPixels::default(),
            bounds,
            corner_radii: Corners::default(),
            content_mask: ContentMask { bounds },
            color: Hsla::default(),
            shape_bounds: bounds,
            shape_corner_radii: Corners::default(),
            inset: false.into(),
            outside_only: false.into(),
            element_bounds: Bounds::default(),
            element_corner_radii: Corners::default(),
        }
    }

    fn test_filter(bounds: Bounds<ScaledPixels>) -> BackdropFilter {
        BackdropFilter {
            bounds,
            content_mask: ContentMask { bounds },
            radius: ScaledPixels(8.),
            opacity: 1.,
            ..Default::default()
        }
    }

    fn batch_orders(scene: &Scene) -> Vec<(PrimitiveKind, Vec<DrawOrder>)> {
        fn orders<T>(items: &[T], order: impl Fn(&T) -> DrawOrder) -> Vec<DrawOrder> {
            items.iter().map(order).collect()
        }
        scene
            .batches()
            .map(|batch| match batch {
                PrimitiveBatch::BackdropFilters(range) => (
                    PrimitiveKind::BackdropFilter,
                    orders(&scene.backdrop_filters[range], |filter| filter.order),
                ),
                PrimitiveBatch::Shadows(range) => (
                    PrimitiveKind::Shadow,
                    orders(&scene.shadows[range], |shadow| shadow.order),
                ),
                PrimitiveBatch::Quads(range) => (
                    PrimitiveKind::Quad,
                    orders(&scene.quads[range], |quad| quad.order),
                ),
                other => panic!("unexpected batch {}", other.label()),
            })
            .collect()
    }

    #[test]
    fn backdrop_snapshot_bounds_clip_output_and_expand_only_for_blur() {
        let viewport = size(DevicePixels(400), DevicePixels(300));
        let mut filter = test_filter(test_bounds(80., 64., 48., 40.));
        filter.content_mask.bounds = test_bounds(88., 72., 28., 24.);
        filter.radius = ScaledPixels(0.);
        assert_eq!(
            filter.snapshot_bounds(viewport),
            Some(bounds(
                point(DevicePixels(88), DevicePixels(72)),
                size(DevicePixels(28), DevicePixels(24))
            ))
        );
        filter.radius = ScaledPixels(4.);
        assert_eq!(
            filter.snapshot_bounds(viewport),
            Some(bounds(
                point(DevicePixels(74), DevicePixels(58)),
                size(DevicePixels(56), DevicePixels(52))
            ))
        );
    }

    #[test]
    fn backdrop_downsampling_follows_sigma_and_sizes_each_scratch_target() {
        let viewport = size(DevicePixels(200), DevicePixels(200));
        let bounds = test_bounds(80., 80., 20., 20.);
        let mut filter = test_filter(bounds);
        for (radius, factor) in [
            (0., 1),
            (0.01, 1),
            (1.9999, 1),
            (2., 1),
            (4., 1),
            (4.9999, 1),
            (5., 2),
            (9.9999, 2),
            (10., 4),
        ] {
            filter.radius = ScaledPixels(radius);
            assert_eq!(filter.blur_downsample(), factor);
            let snapshot = filter.snapshot_bounds(viewport).unwrap();
            let scratch = BackdropScratchSize {
                snapshot: snapshot.size,
                blur: downsampled(snapshot.size, factor),
            };
            let horizontal = filter.uniforms(BackdropPass::Horizontal, snapshot, scratch, viewport);
            assert_eq!(horizontal.downsample_factor, factor as f32);
            assert_eq!(
                horizontal.target_size,
                [scratch.blur.width.0 as f32, scratch.blur.height.0 as f32]
            );
            let factor = factor as f32;
            let expected_sigma = (radius * radius - (factor * factor - 1.) / 12.).sqrt() / factor;
            assert!(
                (horizontal.sigma - expected_sigma).abs() < 0.00001,
                "radius {radius}, factor {factor}: got {} instead of {expected_sigma}",
                horizontal.sigma
            );
            let vertical = filter.uniforms(BackdropPass::Vertical, snapshot, scratch, viewport);
            assert_eq!(vertical.sigma, horizontal.sigma);
            let composite = filter.uniforms(BackdropPass::Composite, snapshot, scratch, viewport);
            assert_eq!(composite.sigma, 0.);
            if radius > 0. {
                assert_eq!(
                    filter
                        .pass_scissor(BackdropPass::Horizontal, snapshot, viewport)
                        .unwrap()
                        .size,
                    scratch.blur
                );
            }
        }

        let mut scene = Scene::default();
        filter.radius = ScaledPixels(0.);
        scene.insert_primitive(filter);
        assert_eq!(
            scene.backdrop_scratch_size(viewport).unwrap(),
            BackdropScratchSize {
                snapshot: size(DevicePixels(20), DevicePixels(20)),
                blur: size(DevicePixels(1), DevicePixels(1)),
            }
        );
        scene.clear();
        filter.radius = ScaledPixels(0.01);
        scene.insert_primitive(filter);
        filter.radius = ScaledPixels(4.);
        scene.insert_primitive(filter);
        let required = scene.backdrop_scratch_size(viewport).unwrap();
        assert_eq!(required.snapshot, size(DevicePixels(48), DevicePixels(48)));
        assert_eq!(required.blur, size(DevicePixels(48), DevicePixels(48)));
    }

    #[test]
    fn backdrop_snapshot_bounds_round_outward_and_stop_at_viewport_edges() {
        let viewport = size(DevicePixels(100), DevicePixels(80));
        let mut filter = test_filter(test_bounds(-3.5, 65.5, 30.75, 30.));
        filter.radius = ScaledPixels(0.);
        assert_eq!(
            filter.snapshot_bounds(viewport),
            Some(bounds(
                point(DevicePixels(0), DevicePixels(65)),
                size(DevicePixels(28), DevicePixels(15))
            ))
        );
        filter.radius = ScaledPixels(4.);
        assert_eq!(
            filter.snapshot_bounds(viewport),
            Some(bounds(
                point(DevicePixels(0), DevicePixels(51)),
                size(DevicePixels(42), DevicePixels(29))
            ))
        );
        filter.bounds = test_bounds(101., 0., 10., 10.);
        filter.content_mask.bounds = filter.bounds;
        assert!(filter.snapshot_bounds(viewport).is_none());
    }

    #[test]
    fn scene_without_filters_keeps_spatial_batch_ordering() {
        let mut scene = Scene::default();
        scene.insert_primitive(test_quad(test_bounds(0., 0., 10., 10.)));
        scene.insert_primitive(test_shadow(test_bounds(100., 100., 10., 10.)));
        scene.finish();

        assert_eq!(
            batch_orders(&scene),
            vec![
                (PrimitiveKind::Shadow, vec![1]),
                (PrimitiveKind::Quad, vec![1]),
            ]
        );
    }

    #[test]
    fn backdrop_filter_orders_disjoint_primitives_around_it() {
        let mut scene = Scene::default();
        scene.insert_primitive(test_quad(test_bounds(0., 0., 10., 10.)));
        scene.insert_primitive(test_filter(test_bounds(100., 100., 10., 10.)));
        scene.insert_primitive(test_shadow(test_bounds(200., 200., 10., 10.)));
        scene.finish();

        assert_eq!(
            batch_orders(&scene),
            vec![
                (PrimitiveKind::Quad, vec![1]),
                (PrimitiveKind::BackdropFilter, vec![2]),
                (PrimitiveKind::Shadow, vec![3]),
            ]
        );
    }

    #[test]
    fn backdrop_filter_splits_active_nested_layers() {
        let mut scene = Scene::default();
        scene.push_layer();
        scene.insert_primitive(test_quad(test_bounds(1., 1., 5., 5.)));
        scene.push_layer();
        scene.insert_primitive(test_shadow(test_bounds(12., 12., 5., 5.)));
        scene.insert_primitive(test_filter(test_bounds(20., 20., 10., 10.)));
        scene.insert_primitive(test_quad(test_bounds(30., 30., 5., 5.)));
        scene.pop_layer();
        scene.pop_layer();
        scene.finish();

        // Layers take the bounds of what they paint, so the outer quad and the nested
        // shadow share an order. Everything painted in either layer before the filter
        // draws below it, and everything after above it.
        assert_eq!(
            batch_orders(&scene),
            vec![
                (PrimitiveKind::Shadow, vec![1]),
                (PrimitiveKind::Quad, vec![1]),
                (PrimitiveKind::BackdropFilter, vec![2]),
                (PrimitiveKind::Quad, vec![3]),
            ]
        );
    }

    #[test]
    fn adjacent_backdrop_filters_use_separate_batches() {
        let mut scene = Scene::default();
        scene.insert_primitive(test_filter(test_bounds(0., 0., 100., 100.)));
        scene.insert_primitive(test_filter(test_bounds(25., 25., 50., 50.)));
        scene.finish();

        assert_eq!(
            batch_orders(&scene),
            vec![
                (PrimitiveKind::BackdropFilter, vec![1]),
                (PrimitiveKind::BackdropFilter, vec![2]),
            ]
        );
    }

    #[test]
    fn replayed_layer_keeps_its_backdrop_filter_barrier() {
        let mut cached_scene = Scene::default();
        cached_scene.push_layer();
        cached_scene.insert_primitive(test_quad(test_bounds(0., 0., 10., 10.)));
        cached_scene.insert_primitive(test_filter(test_bounds(100., 100., 10., 10.)));
        cached_scene.insert_primitive(test_quad(test_bounds(200., 200., 10., 10.)));
        cached_scene.pop_layer();
        cached_scene.finish();

        let mut scene = Scene::default();
        scene.replay(0..cached_scene.len(), &cached_scene);
        scene.finish();

        let expected = vec![
            (PrimitiveKind::Quad, vec![1]),
            (PrimitiveKind::BackdropFilter, vec![2]),
            (PrimitiveKind::Quad, vec![3]),
        ];
        assert_eq!(batch_orders(&cached_scene), expected);
        assert_eq!(batch_orders(&scene), expected);
    }

    #[test]
    fn replayed_backdrop_filter_keeps_its_barrier() {
        let mut cached_scene = Scene::default();
        cached_scene.insert_primitive(test_quad(test_bounds(0., 0., 10., 10.)));
        cached_scene.insert_primitive(test_filter(test_bounds(100., 100., 10., 10.)));
        cached_scene.insert_primitive(test_shadow(test_bounds(200., 200., 10., 10.)));

        let mut scene = Scene::default();
        scene.insert_primitive(test_shadow(test_bounds(300., 300., 10., 10.)));
        scene.replay(0..cached_scene.len(), &cached_scene);
        scene.insert_primitive(test_quad(test_bounds(400., 400., 10., 10.)));
        scene.finish();

        assert_eq!(
            batch_orders(&scene),
            vec![
                (PrimitiveKind::Shadow, vec![1]),
                (PrimitiveKind::Quad, vec![1]),
                (PrimitiveKind::BackdropFilter, vec![2]),
                (PrimitiveKind::Shadow, vec![3]),
                (PrimitiveKind::Quad, vec![3]),
            ]
        );
    }
}
