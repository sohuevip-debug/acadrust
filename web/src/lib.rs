use std::collections::{HashMap, HashSet};
use std::cell::RefCell;
use std::io::Cursor;

use acadrust::render::{
    compile, CompileOptions, DisplaySpace, Renderer, RendererConfig, Scene, StandardVisualStyle,
    View, VisualStyleRequest,
};
use acadrust::objects::ObjectType;
use acadrust::{CadDocument, DwgReader, Vector3};
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use web_sys::HtmlCanvasElement;

fn js_error(error: impl std::fmt::Display) -> JsValue {
    JsValue::from_str(&error.to_string())
}

#[inline]
fn wgpu_webgl_max_texture_size() -> u32 {
    web_sys::WebGl2RenderingContext::MAX_TEXTURE_SIZE
}

#[inline]
fn wgpu_webgl_max_renderbuffer_size() -> u32 {
    web_sys::WebGl2RenderingContext::MAX_RENDERBUFFER_SIZE
}

#[inline]
fn wgpu_webgl_version() -> u32 {
    web_sys::WebGl2RenderingContext::VERSION
}

thread_local! {
    static PENDING_DOCUMENT: RefCell<Option<CadDocument>> = const { RefCell::new(None) };
    static PENDING_COMPILED: RefCell<Option<(CadDocument, CompileOptions, Scene)>> = const { RefCell::new(None) };
    static PENDING_FONT_FILES: RefCell<Vec<(String, Vec<u8>, String)>> = const { RefCell::new(Vec::new()) };
    static PENDING_FONT_ALIASES: RefCell<Vec<(String, String)>> = const { RefCell::new(Vec::new()) };
    static VIEWER_INIT_STAGE: RefCell<String> = const { RefCell::new(String::new()) };
}

fn set_viewer_init_stage(stage: impl Into<String>) {
    VIEWER_INIT_STAGE.with(|value| *value.borrow_mut() = stage.into());
}

/// Current WebGL2 initialization sub-stage, readable while async initialization is pending.
#[wasm_bindgen]
pub fn viewer_init_stage() -> String {
    VIEWER_INIT_STAGE.with(|value| value.borrow().clone())
}

/// A persistent browser viewer. The document and GPU resources stay alive so
/// camera changes only update the camera uniform and redraw the existing scene.
#[wasm_bindgen]
pub struct Viewer {
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    renderer: Renderer,
    document: CadDocument,
    options: CompileOptions,
    scene: Scene,
    view: View,
}

#[wasm_bindgen]
impl Viewer {
    /// Render the current camera state to the canvas.
    pub fn render(&mut self) -> Result<(), JsValue> {
        let frame = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(frame)
            | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => frame,
            other => return Err(js_error(format!("canvas surface unavailable: {other:?}"))),
        };
        let target = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("acadrust-wasm-viewer"),
            });
        self.renderer.render(
            &mut encoder,
            &target,
            &self.view,
            (self.config.width, self.config.height),
            &self.queue,
        );
        self.queue.submit(Some(encoder.finish()));
        self.queue.present(frame);
        Ok(())
    }

    /// Update the drawing-buffer size after JavaScript resizes the canvas.
    pub fn resize(&mut self, width: u32, height: u32) -> Result<(), JsValue> {
        let width = width.max(1);
        let height = height.max(1);
        if self.config.width == width && self.config.height == height {
            return Ok(());
        }
        self.config.width = width;
        self.config.height = height;
        self.surface.configure(&self.device, &self.config);
        self.renderer.resize(&self.device, width, height);
        self.render()
    }

    /// Frame the drawing on the current orientation.
    pub fn fit(&mut self) -> Result<(), JsValue> {
        self.view
            .frame(&self.scene, self.config.width, self.config.height);
        self.render()
    }

    /// Restore the plan extents view.
    pub fn home(&mut self) -> Result<(), JsValue> {
        self.view = View::zoom_extents(&self.scene, self.config.width, self.config.height);
        self.render()
    }

    /// Zoom around a canvas-pixel position. A factor below one zooms in.
    pub fn zoom_at(&mut self, factor: f64, x: f64, y: f64) -> Result<(), JsValue> {
        if !factor.is_finite() || factor <= 0.0 {
            return Err(js_error("zoom factor must be positive"));
        }
        let old_offset = self.cursor_offset(x, y);
        self.view.height = (self.view.height * factor).clamp(1e-9, 1e300);
        let new_offset = self.cursor_offset(x, y);
        self.view.target = self.view.target + (old_offset - new_offset);
        self.render()
    }

    /// Pan by a screen-pixel drag delta.
    pub fn pan(&mut self, dx: f64, dy: f64) -> Result<(), JsValue> {
        if !dx.is_finite() || !dy.is_finite() {
            return Err(js_error("pan delta must be finite"));
        }
        let scale = self.view.height / self.config.height.max(1) as f64;
        let (right, up, _) = self.view.basis();
        self.view.target = self.view.target + right * (-dx * scale) + up * (dy * scale);
        self.render()
    }

    /// Apply a coalesced zoom and pan, then submit exactly one frame.
    /// This is the high-frequency navigation entry point used by the browser.
    pub fn navigate(
        &mut self,
        factor: f64,
        x: f64,
        y: f64,
        dx: f64,
        dy: f64,
    ) -> Result<(), JsValue> {
        if !factor.is_finite() || factor <= 0.0 || !dx.is_finite() || !dy.is_finite() {
            return Err(js_error("navigation values must be finite and zoom positive"));
        }
        if factor != 1.0 {
            if !x.is_finite() || !y.is_finite() {
                return Err(js_error("zoom position must be finite"));
            }
            let old_offset = self.cursor_offset(x, y);
            self.view.height = (self.view.height * factor).clamp(1e-9, 1e300);
            let new_offset = self.cursor_offset(x, y);
            self.view.target = self.view.target + (old_offset - new_offset);
        }
        if dx != 0.0 || dy != 0.0 {
            let scale = self.view.height / self.config.height.max(1) as f64;
            let (right, up, _) = self.view.basis();
            self.view.target = self.view.target + right * (-dx * scale) + up * (dy * scale);
        }
        self.render()
    }

    /// Roll the view around a canvas-pixel position.
    pub fn rotate_at(&mut self, radians: f64, x: f64, y: f64) -> Result<(), JsValue> {
        if !radians.is_finite() {
            return Err(js_error("rotation must be finite"));
        }
        let old_offset = self.cursor_offset(x, y);
        self.view.twist += radians;
        let new_offset = self.cursor_offset(x, y);
        self.view.target = self.view.target + (old_offset - new_offset);
        self.render()
    }

    /// Roll about the view center. Positive radians turn the model clockwise.
    pub fn roll(&mut self, radians: f64) -> Result<(), JsValue> {
        if !radians.is_finite() {
            return Err(js_error("roll must be finite"));
        }
        self.view.twist += radians;
        self.render()
    }

    /// Primitive counts in the compiled scene and uploaded GPU buffers.
    /// Order: strokes, fills, glyphs, pictures, fallbacks, skipped, GPU stroke instances, GPU fills, GPU surfaces.
    pub fn render_stats(&self) -> Vec<u32> {
        let (gpu_strokes, gpu_fills, gpu_surfaces) = self.renderer.primitive_counts();
        vec![self.scene.strokes.len() as u32, self.scene.fills.len() as u32,
            self.scene.glyphs.len() as u32, self.scene.pictures.len() as u32,
            self.scene.fallbacks.len() as u32, self.scene.skipped.len() as u32,
            gpu_strokes, gpu_fills, gpu_surfaces]
    }

    /// Layout tabs in the drawing, in tab order. Model space is always first.
    pub fn layout_names(&self) -> Vec<String> {
        let mut layouts: Vec<(i16, String)> = self
            .document
            .objects
            .values()
            .filter_map(|object| match object {
                ObjectType::Layout(layout)
                    if !layout.name.is_empty() && !layout.name.eq_ignore_ascii_case("Model") =>
                {
                    Some((layout.tab_order, layout.name.clone()))
                }
                _ => None,
            })
            .collect();
        layouts.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        layouts.dedup_by(|a, b| a.1.eq_ignore_ascii_case(&b.1));
        let mut names = Vec::with_capacity(layouts.len() + 1);
        names.push("Model".to_string());
        names.extend(layouts.into_iter().map(|(_, name)| name));
        names
    }

    /// Select model space or a named layout tab and frame it.
    pub fn set_layout(&mut self, name: String) -> Result<(), JsValue> {
        let trimmed = name.trim();
        let space = if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("model") {
            DisplaySpace::Model
        } else {
            let exists = self.document.objects.values().any(|object| {
                matches!(
                    object,
                    ObjectType::Layout(layout) if layout.name.eq_ignore_ascii_case(trimmed)
                )
            });
            if !exists {
                return Err(js_error(format!("unknown layout: {trimmed}")));
            }
            DisplaySpace::Layout(trimmed.to_string())
        };
        self.renderer.clear_selection();
        self.options.space = space;
        self.scene = compile(&self.document, &self.options);
        self.view = View::zoom_extents(&self.scene, self.config.width, self.config.height);
        self.renderer.prepare(
            &self.device,
            &self.queue,
            &self.scene,
            &self.view,
            (self.config.width, self.config.height),
        );
        self.render()
    }

    /// Select a built-in style or restore the drawing's active viewport style.
    pub fn set_visual_style(&mut self, name: String) -> Result<(), JsValue> {
        let trimmed = name.trim();
        self.options.visual_style = if trimmed.is_empty()
            || trimmed.eq_ignore_ascii_case("active viewport")
            || trimmed.eq_ignore_ascii_case("activeviewport")
        {
            VisualStyleRequest::ActiveViewport
        } else {
            let kind = StandardVisualStyle::from_name(trimmed)
                .ok_or_else(|| js_error(format!("unknown visual style: {trimmed}")))?;
            VisualStyleRequest::Standard(kind)
        };
        self.scene = compile(&self.document, &self.options);
        self.renderer.prepare(
            &self.device,
            &self.queue,
            &self.scene,
            &self.view,
            (self.config.width, self.config.height),
        );
        self.render()
    }

    /// Layer names in drawing-table order.
    pub fn layer_names(&self) -> Vec<String> {
        self.document.layers.iter().map(|layer| layer.name.clone()).collect()
    }

    /// Whether each layer is currently visible (not off and not frozen).
    /// The order matches layer_names().
    pub fn layer_visibility(&self) -> Vec<u8> {
        self.document.layers.iter().map(|layer| u8::from(layer.is_visible())).collect()
    }

    /// Whether each layer is explicitly turned off (independent of frozen state).
    pub fn layer_off(&self) -> Vec<u8> {
        self.document.layers.iter().map(|layer| u8::from(layer.is_off())).collect()
    }

    /// Set the explicit frozen state without changing the off/on state.
    pub fn set_layer_frozen(&mut self, name: String, frozen: bool) -> Result<(), JsValue> {
        {
            let layer = self.document.layers.get_mut(&name)
                .ok_or_else(|| js_error(format!("unknown layer: {name}")))?;
            if frozen {
                layer.freeze();
            } else {
                layer.thaw();
            }
        }
        self.renderer.clear_selection();
        self.scene = compile(&self.document, &self.options);
        self.renderer.prepare(
            &self.device,
            &self.queue,
            &self.scene,
            &self.view,
            (self.config.width, self.config.height),
        );
        self.render()
    }

    /// Whether each layer is frozen. The order matches layer_names().
    pub fn layer_frozen(&self) -> Vec<u8> {
        self.document.layers.iter().map(|layer| u8::from(layer.is_frozen())).collect()
    }

    /// Whether each layer is locked. Locking does not hide a layer.
    /// The order matches layer_names().
    pub fn layer_locked(&self) -> Vec<u8> {
        self.document.layers.iter().map(|layer| u8::from(layer.is_locked())).collect()
    }

    /// Turn a layer on or off, preserving its independent frozen/locked state.
    pub fn set_layer_visibility(&mut self, name: String, visible: bool) -> Result<(), JsValue> {
        {
            let layer = self.document.layers.get_mut(&name)
                .ok_or_else(|| js_error(format!("unknown layer: {name}")))?;
            if visible {
                layer.turn_on();
            } else {
                layer.turn_off();
            }
        }
        self.renderer.clear_selection();
        self.scene = compile(&self.document, &self.options);
        self.renderer.prepare(
            &self.device,
            &self.queue,
            &self.scene,
            &self.view,
            (self.config.width, self.config.height),
        );
        self.render()
    }

    /// Convert a canvas pixel to a point on the current view plane.
    /// In plan view this is a drawing XY coordinate; in 3D it is explicitly
    /// a point on the plane parallel to the screen through the view target.
    pub fn screen_to_view_plane(&self, x: f64, y: f64) -> Result<Vec<f64>, JsValue> {
        if !x.is_finite() || !y.is_finite() {
            return Err(js_error("measurement position must be finite"));
        }
        let point = self.view.screen_to_view_plane(
            x,
            y,
            self.config.width,
            self.config.height,
        );
        Ok(vec![point.x, point.y, point.z])
    }

    /// Entity under a canvas-pixel position without selecting it. Returns the
    /// handle as AutoCAD prints it, for example `0x1F`.
    pub fn pick_at(&self, x: f64, y: f64, tolerance: f64) -> Result<Option<String>, JsValue> {
        Ok(self
            .pick_handle(x, y, tolerance)?
            .map(|handle| handle.to_string()))
    }

    /// Select the entity under a canvas-pixel position. Returns its handle, or
    /// `null` when the click missed and the selection was cleared.
    pub fn select_at(
        &mut self,
        x: f64,
        y: f64,
        tolerance: f64,
    ) -> Result<Option<String>, JsValue> {
        let handle = self.pick_handle(x, y, tolerance)?;
        if self.renderer.set_single_selection(handle) {
            self.refresh_selection()?;
        }
        Ok(handle.map(|handle| handle.to_string()))
    }

    /// Text style font references: style name, primary font, big font,
    /// TrueType face, and whether the style is a shape file.
    pub fn text_style_info(&self) -> Vec<String> {
        self.document.text_styles.iter().flat_map(|style| [
            style.name.clone(),
            style.font_file.clone(),
            style.big_font_file.clone(),
            style.true_type_font.clone(),
            style.is_shape_file.to_string(),
        ]).collect()
    }

    /// Register a font resource and its catalog-provided character encoding.
    pub fn add_font_resource(&mut self, name: String, bytes: Vec<u8>, encoding: String) {
        self.options.font_files.retain(|(existing, _)| !existing.eq_ignore_ascii_case(&name));
        self.options.font_encodings.retain(|(existing, _)| !existing.eq_ignore_ascii_case(&name));
        self.options.font_files.push((name.clone(), bytes));
        if !encoding.is_empty() {
            self.options.font_encodings.push((name, encoding));
        }
    }

    /// Inspect registered SHX resources: [name, bytes, parsed shape count, sample glyph hits].
    pub fn font_resource_report(&self) -> Vec<String> {
        const SAMPLE: &str = "图层颜色白色黄色蓝色洋红";
        self.options.font_files.iter().flat_map(|(name, bytes)| {
            let encoding = self.options.font_encodings.iter()
                .find(|(font, _)| font.eq_ignore_ascii_case(name))
                .map(|(_, value)| value.as_str()).unwrap_or("gbk");
            let parsed = acadrust::render::inspect_shx_font(bytes, encoding, SAMPLE);
            let (shapes, hits, status) = match parsed {
                Some((shapes, hits)) => (shapes, hits, "parsed"),
                None => (0, 0, "parse-failed"),
            };
            [name.clone(), bytes.len().to_string(), shapes.to_string(), hits.to_string(), status.to_string()]
        }).collect()
    }

    /// Register a catalog alias for an already-loaded font resource.
    /// The underlying SHX/BigFont bytes are kept only once.
    pub fn add_font_alias(&mut self, alias: String, target: String) {
        self.options.font_aliases.retain(|(existing, _)| !existing.eq_ignore_ascii_case(&alias));
        self.options.font_aliases.push((alias.clone(), target.clone()));
        if let Some((_, encoding)) = self.options.font_encodings.iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(&target))
            .cloned()
        {
            self.options.font_encodings.retain(|(name, _)| !name.eq_ignore_ascii_case(&alias));
            if !encoding.is_empty() {
                self.options.font_encodings.push((alias, encoding));
            }
        }
    }

    /// Recompile once after all automatic font resources have been registered.
    pub fn apply_font_resources(&mut self) -> Result<(), JsValue> {
        self.scene = compile(&self.document, &self.options);
        self.renderer.prepare(
            &self.device,
            &self.queue,
            &self.scene,
            &self.view,
            (self.config.width, self.config.height),
        );
        self.render()
    }

    /// Basic properties for a selected entity, as alternating label/value strings.
    /// Block contents are reported through the selectable outer INSERT handle.
    pub fn entity_info(&self, handle_text: String) -> Result<Vec<String>, JsValue> {
        let raw = handle_text.trim().trim_start_matches("0x").trim_start_matches("0X");
        let value = u64::from_str_radix(raw, 16)
            .map_err(|_| js_error(format!("invalid entity handle: {handle_text}")))?;
        let handle = acadrust::Handle::new(value);
        let entity = self.document.get_entity(handle)
            .ok_or_else(|| js_error(format!("entity not found: {handle_text}")))?;
        let view = entity.as_entity();
        let bounds = view.bounding_box();
        Ok(vec![
            "Handle".to_string(), handle.to_string(),
            "类型".to_string(), view.entity_type().to_string(),
            "图层".to_string(), view.layer().to_string(),
            "颜色".to_string(), format!("{:?}", view.color()),
            "线宽".to_string(), format!("{:?}", view.line_weight()),
            "透明度".to_string(), format!("{:?}", view.transparency()),
            "不可见".to_string(), view.is_invisible().to_string(),
            "包围盒".to_string(), format!("{:?}", bounds),
        ])
    }

    /// Entity type counts from the parsed document, returned as alternating
    /// type/count strings. This is independent of the active Model/Layout view.
    pub fn entity_type_counts(&self) -> Vec<String> {
        let mut counts: HashMap<&'static str, usize> = HashMap::new();
        for entity in self.document.entities() {
            *counts.entry(acadrust::render::entity_kind(entity)).or_default() += 1;
        }
        let mut entries: Vec<_> = counts.into_iter().collect();
        entries.sort_unstable_by(|a, b| a.0.cmp(b.0));
        entries
            .into_iter()
            .flat_map(|(kind, count)| [kind.to_string(), count.to_string()])
            .collect()
    }

    /// Per-entity display status for the currently compiled Model/Layout.
    /// Each record is [handle, parsed type, status, reason]. Status is one of:
    /// rendered, partial, fallback, skipped, or not_in_scene.
    pub fn entity_display_report(&self) -> Vec<String> {
        let mut rendered = HashSet::new();
        for source in self.scene.strokes.iter()
            .filter(|item| item.path != acadrust::render::DrawPath::Fallback)
            .map(|item| &item.source)
            .chain(self.scene.fills.iter().map(|item| &item.source))
            .chain(self.scene.glyphs.iter().map(|item| &item.source))
            .chain(self.scene.pictures.iter().map(|item| &item.source))
        {
            rendered.insert(source.handle);
        }

        let mut fallbacks: HashMap<acadrust::Handle, Vec<String>> = HashMap::new();
        for item in &self.scene.fallbacks {
            fallbacks.entry(item.source.handle).or_default()
                .push(format!("{}: no dedicated display mapping", item.kind));
        }
        let mut skipped: HashMap<acadrust::Handle, Vec<String>> = HashMap::new();
        for item in &self.scene.skipped {
            skipped.entry(item.source.handle).or_default()
                .push(format!("{}: {}", item.kind, item.reason));
        }

        let mut report = Vec::new();
        for entity in self.document.entities() {
            let handle = entity.common().handle;
            let has_rendered = rendered.contains(&handle);
            let fallback_reasons = fallbacks.remove(&handle).unwrap_or_default();
            let skipped_reasons = skipped.remove(&handle).unwrap_or_default();
            let has_fallback = !fallback_reasons.is_empty();
            let has_skipped = !skipped_reasons.is_empty();
            let status = match (has_rendered, has_fallback, has_skipped) {
                (true, false, false) => "rendered",
                (true, _, _) => "partial",
                (false, true, _) => "fallback",
                (false, false, true) => "skipped",
                (false, false, false) => "not_in_scene",
            };
            let reason = fallback_reasons.into_iter()
                .chain(skipped_reasons)
                .collect::<Vec<_>>()
                .join("; ");
            report.extend([
                handle.to_string(),
                entity.as_entity().entity_type().to_string(),
                status.to_string(),
                reason,
            ]);
        }
        report
    }

    /// Clear the selection and redraw.
    pub fn clear_selection(&mut self) -> Result<(), JsValue> {
        if self.renderer.clear_selection() {
            self.refresh_selection()?;
        }
        Ok(())
    }

    fn pick_handle(
        &self,
        x: f64,
        y: f64,
        tolerance: f64,
    ) -> Result<Option<acadrust::Handle>, JsValue> {
        if !x.is_finite() || !y.is_finite() || !tolerance.is_finite() {
            return Err(js_error("pick position must be finite"));
        }
        Ok(self
            .scene
            .pick_screen(
                &self.view,
                (self.config.width, self.config.height),
                x,
                y,
                tolerance,
            )
            .map(|source| source.selection_handle()))
    }

    fn refresh_selection(&mut self) -> Result<(), JsValue> {
        self.renderer.prepare_selection(&self.device, &self.queue, &self.scene);
        self.render()
    }

    fn cursor_offset(&self, x: f64, y: f64) -> Vector3 {
        let width = self.config.width.max(1) as f64;
        let height = self.config.height.max(1) as f64;
        let scale = self.view.height / height;
        let u = (x - width * 0.5) * scale;
        let v = -(y - height * 0.5) * scale;
        let (right, up, _) = self.view.basis();
        right * u + up * v
    }

    async fn create_inner(
        canvas: HtmlCanvasElement,
        bytes: Vec<u8>,
    ) -> Result<Viewer, JsValue> {
        Self::create_inner_named(canvas, bytes, "drawing.dwg".to_string()).await
    }

    async fn create_inner_named(
        canvas: HtmlCanvasElement,
        bytes: Vec<u8>,
        file_name: String,
    ) -> Result<Viewer, JsValue> {
        let extension = file_name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
        let document = match extension.as_str() {
            "dxf" => {
                let reader = acadrust::DxfReader::from_reader(Cursor::new(bytes))
                    .map_err(js_error)?;
                reader.read().map_err(js_error)?
            }
            "dwg" => DwgReader::from_stream(Cursor::new(bytes))
                .read()
                .map_err(js_error)?,
            _ => return Err(js_error(format!(
                "目前仅支持 DWG / DXF 二维图纸，不支持 .{extension}"
            ))),
        };
        let options = CompileOptions::default();
        let scene = compile(&document, &options);
        Self::from_parts(canvas, document, options, scene).await
    }

    async fn from_parts(
        canvas: HtmlCanvasElement,
        document: CadDocument,
        options: CompileOptions,
        scene: Scene,
    ) -> Result<Viewer, JsValue> {
        set_viewer_init_stage("创建 WebGL2 Canvas surface");
        let width = canvas.width().max(1);
        let height = canvas.height().max(1);
        let view = View::zoom_extents(&scene, width, height);
        // This viewer targets broad browser compatibility, including Android Chrome.
        // Do not prefer WebGPU merely because navigator.gpu exists: some browser/runtime
        // combinations expose an incomplete WebGPU adapter API. Force wgpu's WebGL2 backend.
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::GL,
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        let surface: wgpu::Surface<'static> = instance
            .create_surface(wgpu::SurfaceTarget::Canvas(canvas.clone()))
            .map_err(js_error)?;
        set_viewer_init_stage("请求 WebGL2 GPU adapter（浏览器驱动）");
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                compatible_surface: Some(&surface),
                ..Default::default()
            })
            .await
            .map_err(js_error)?;
        set_viewer_init_stage("GPU adapter 已取得，正在请求 device/queue");
        // WebGL2 has no compute-shader support. The generic wgpu default
        // limits request 65535 compute workgroups, which exceeds the GL
        // backend's supported value (0) and makes device creation fail.
        // Use the limits profile intended for WebGL2 / downlevel adapters.
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                required_limits: wgpu::Limits::downlevel_webgl2_defaults(),
                ..Default::default()
            })
            .await
            .map_err(js_error)?;
        set_viewer_init_stage("GPU device 已创建，正在查询 Canvas surface 能力");
        let mut config = surface
            .get_default_config(&adapter, width, height)
            .ok_or_else(|| js_error("the adapter has no compatible canvas format"))?;
        // wgpu-hal's WebGL2 backend compiles a fullscreen sRGB presentation
        // shader inside surface.configure() for sRGB formats. Prefer linear
        // RGBA8 when supported: browser canvas output is still valid, and this
        // avoids that extra shader compilation in the fragile initialization path.
        let capabilities = surface.get_capabilities(&adapter);
        if capabilities.formats.contains(&wgpu::TextureFormat::Rgba8Unorm) {
            config.format = wgpu::TextureFormat::Rgba8Unorm;
        }
        // Probe the exact WebGL2 texture allocation used by the WebGL surface
        // backend before entering wgpu's synchronous surface.configure call.
        // This distinguishes a driver/context/texture-storage stall from a
        // later framebuffer or wgpu presentation setup problem.
        let gl = canvas
            .get_context("webgl2")
            .map_err(|_| js_error("Canvas getContext(webgl2) failed"))?
            .ok_or_else(|| js_error("Canvas WebGL2 context is unavailable after wgpu device creation"))?
            .dyn_into::<web_sys::WebGl2RenderingContext>()
            .map_err(|_| js_error("Canvas returned a non-WebGL2 context"))?;
        let max_texture_size = gl.get_parameter(wgpu_webgl_max_texture_size())
            .map_err(|_| js_error("WebGL2 MAX_TEXTURE_SIZE query failed"))?
            .as_f64()
            .unwrap_or(0.0) as u32;
        let max_renderbuffer_size = gl.get_parameter(wgpu_webgl_max_renderbuffer_size())
            .map_err(|_| js_error("WebGL2 MAX_RENDERBUFFER_SIZE query failed"))?
            .as_f64()
            .unwrap_or(0.0) as u32;
        let gl_version = gl.get_parameter(wgpu_webgl_version())
            .ok()
            .and_then(|value| value.as_string())
            .unwrap_or_else(|| "unknown".to_string());
        if gl.is_context_lost() {
            return Err(js_error("WebGL2 context was lost before surface.configure"));
        }
        if config.width > max_texture_size || config.height > max_texture_size {
            return Err(js_error(format!(
                "Canvas {}×{} exceeds WebGL2 MAX_TEXTURE_SIZE {}",
                config.width, config.height, max_texture_size
            )));
        }
        set_viewer_init_stage(format!(
            "WebGL2 context正常（{}，MAX_TEXTURE_SIZE={}，MAX_RENDERBUFFER_SIZE={}），模拟 wgpu Canvas resize（{}×{}）",
            gl_version, max_texture_size, max_renderbuffer_size, config.width, config.height
        ));
        // Match the first operations performed by wgpu-hal's WebGL Surface::configure.
        // Setting canvas width/height resets the drawing buffer, so verify that this
        // exact operation does not lose or stall the context before entering wgpu.
        canvas.set_width(config.width);
        canvas.set_height(config.height);
        if gl.is_context_lost() {
            return Err(js_error("WebGL2 context lost after wgpu-style canvas resize"));
        }
        set_viewer_init_stage("Canvas resize 探测通过，模拟 wgpu 的 swapchain texture 创建");
        let probe_texture = gl.create_texture()
            .ok_or_else(|| js_error("WebGL2 could not create a diagnostic texture"))?;
        gl.bind_texture(web_sys::WebGl2RenderingContext::TEXTURE_2D, Some(&probe_texture));
        gl.tex_storage_2d(
            web_sys::WebGl2RenderingContext::TEXTURE_2D,
            1,
            web_sys::WebGl2RenderingContext::RGBA8,
            config.width as i32,
            config.height as i32,
        );
        let texture_error = gl.get_error();
        if texture_error != web_sys::WebGl2RenderingContext::NO_ERROR {
            gl.bind_texture(web_sys::WebGl2RenderingContext::TEXTURE_2D, None);
            gl.delete_texture(Some(&probe_texture));
            return Err(js_error(format!(
                "WebGL2 {}×{} RGBA8 纹理分配失败，GL error=0x{:04X}",
                config.width, config.height, texture_error
            )));
        }
        set_viewer_init_stage("纹理分配通过，正在测试 framebuffer 附着与完整性");
        let probe_framebuffer = gl.create_framebuffer()
            .ok_or_else(|| js_error("WebGL2 could not create a diagnostic framebuffer"))?;
        gl.bind_framebuffer(web_sys::WebGl2RenderingContext::FRAMEBUFFER, Some(&probe_framebuffer));
        gl.framebuffer_texture_2d(
            web_sys::WebGl2RenderingContext::FRAMEBUFFER,
            web_sys::WebGl2RenderingContext::COLOR_ATTACHMENT0,
            web_sys::WebGl2RenderingContext::TEXTURE_2D,
            Some(&probe_texture),
            0,
        );
        let framebuffer_status = gl.check_framebuffer_status(web_sys::WebGl2RenderingContext::FRAMEBUFFER);
        let framebuffer_error = gl.get_error();
        gl.bind_framebuffer(web_sys::WebGl2RenderingContext::FRAMEBUFFER, None);
        gl.bind_texture(web_sys::WebGl2RenderingContext::TEXTURE_2D, None);
        gl.delete_framebuffer(Some(&probe_framebuffer));
        gl.delete_texture(Some(&probe_texture));
        if framebuffer_error != web_sys::WebGl2RenderingContext::NO_ERROR {
            return Err(js_error(format!(
                "WebGL2 framebuffer 检查产生 GL error=0x{:04X}", framebuffer_error
            )));
        }
        if framebuffer_status != web_sys::WebGl2RenderingContext::FRAMEBUFFER_COMPLETE {
            return Err(js_error(format!(
                "WebGL2 framebuffer 不完整，status=0x{:04X}", framebuffer_status
            )));
        }
        if gl.is_context_lost() {
            return Err(js_error("WebGL2 context was lost during texture/framebuffer diagnostics"));
        }
        set_viewer_init_stage(format!(
            "纹理与 framebuffer 探测均通过（{}×{}，RGBA8），正在调用 wgpu surface.configure（{:?}）",
            config.width, config.height, config.format
        ));
        surface.configure(&device, &config);
        set_viewer_init_stage("Canvas surface.configure 已返回，正在创建渲染管线与着色器");
        let mut renderer = Renderer::new(
            &device,
            &queue,
            &RendererConfig {
                format: config.format,
                // CAD line strokes are analytically antialiased in the shader;
                // avoid 4x MSAA over a full-screen drawing on every pan/zoom.
                samples: 1,
                ..RendererConfig::default()
            },
        );
        set_viewer_init_stage("正在上传图元并创建 GPU buffers");
        renderer.resize(&device, width, height);
        renderer.prepare(&device, &queue, &scene, &view, (width, height));
        set_viewer_init_stage("WebGL2 初始化完成");
        Ok(Viewer {
            surface,
            device,
            queue,
            config,
            renderer,
            document,
            options,
            scene,
            view,
        })
    }
}

/// Render a DWG byte buffer into `canvas` using the persistent viewer path.
#[wasm_bindgen]
pub async fn render_dwg(canvas: HtmlCanvasElement, bytes: Vec<u8>) -> Result<(), JsValue> {
    let mut viewer = Viewer::create_inner(canvas, bytes).await?;
    viewer.render()
}

/// Create a persistent viewer from a DWG byte buffer.
#[wasm_bindgen]
pub async fn create_viewer(canvas: HtmlCanvasElement, bytes: Vec<u8>) -> Result<Viewer, JsValue> {
    Viewer::create_inner(canvas, bytes).await
}

/// Parse a DWG or DXF file without compiling its display scene.
/// The document is held until create_viewer_from_parsed is called.
#[wasm_bindgen]
pub fn parse_document_from_file(bytes: Vec<u8>, file_name: String) -> Result<usize, JsValue> {
    let extension = file_name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    let document = match extension.as_str() {
        "dxf" => {
            let reader = acadrust::DxfReader::from_reader(Cursor::new(bytes)).map_err(js_error)?;
            reader.read().map_err(js_error)?
        }
        "dwg" => DwgReader::from_stream(Cursor::new(bytes)).read().map_err(js_error)?,
        _ => return Err(js_error(format!("目前仅支持 DWG / DXF 二维图纸，不支持 .{extension}"))),
    };
    let entity_count = document.entities().count();
    PENDING_DOCUMENT.with(|slot| *slot.borrow_mut() = Some(document));
    PENDING_FONT_FILES.with(|slot| slot.borrow_mut().clear());
    PENDING_FONT_ALIASES.with(|slot| slot.borrow_mut().clear());
    Ok(entity_count)
}

/// Text style font references available before scene compilation.
#[wasm_bindgen]
pub fn pending_text_style_info() -> Vec<String> {
    PENDING_DOCUMENT.with(|slot| slot.borrow().as_ref().map(|document| {
        document.text_styles.iter().flat_map(|style| [
            style.name.clone(), style.font_file.clone(), style.big_font_file.clone(),
            style.true_type_font.clone(), style.is_shape_file.to_string(),
        ]).collect()
    }).unwrap_or_default())
}

/// Text entities with their owning block and referenced STYLE name.
/// The flattened records are [block name, handle, entity kind, style name, text].
#[wasm_bindgen]
pub fn pending_text_style_usage() -> Vec<String> {
    PENDING_DOCUMENT.with(|slot| {
        let document = slot.borrow();
        let Some(document) = document.as_ref() else { return Vec::new(); };
        let mut records = Vec::new();
        for block in document.block_records.iter() {
            for handle in &block.entity_handles {
                let Some(entity) = document.get_entity(*handle) else { continue; };
                let (kind, style, value) = match entity {
                    acadrust::entities::EntityType::Text(text) => ("TEXT", text.style.as_str(), text.value.as_str()),
                    acadrust::entities::EntityType::MText(text) => ("MTEXT", text.style.as_str(), text.value.as_str()),
                    acadrust::entities::EntityType::AttributeEntity(text) => ("ATTRIB", text.text_style.as_str(), text.value.as_str()),
                    acadrust::entities::EntityType::AttributeDefinition(text) => ("ATTDEF", text.text_style.as_str(), text.default_value.as_str()),
                    _ => continue,
                };
                records.extend([
                    block.name.clone(),
                    handle.to_string(),
                    kind.to_string(),
                    style.to_string(),
                    value.to_string(),
                ]);
            }
        }
        records
    })
}

/// Native ACAD_TABLE placement and dimensions, grouped by owning block.
/// Each record contains 20 strings: block, handle, block name, table style,
/// flow direction, insertion xyz, horizontal xyz, normal xyz, row/column counts,
/// row heights, column widths, total width and total height.
#[wasm_bindgen]
pub fn pending_table_info() -> Vec<String> {
    PENDING_DOCUMENT.with(|slot| {
        let document = slot.borrow();
        let Some(document) = document.as_ref() else { return Vec::new(); };
        let mut records = Vec::new();
        for block in document.block_records.iter() {
            for handle in &block.entity_handles {
                let Some(acadrust::entities::EntityType::Table(table)) = document.get_entity(*handle) else { continue; };
                let row_heights = table.rows.iter().map(|row| row.height.to_string()).collect::<Vec<_>>().join(",");
                let column_widths = table.columns.iter().map(|column| column.width.to_string()).collect::<Vec<_>>().join(",");
                let total_height: f64 = table.rows.iter().map(|row| row.height).sum();
                let total_width: f64 = table.columns.iter().map(|column| column.width).sum();
                let (style_name, flow_direction) = table.table_style_handle.as_ref()
                    .and_then(|style_handle| document.objects.get(style_handle))
                    .and_then(|object| match object {
                        acadrust::objects::ObjectType::TableStyle(style) =>
                            Some((style.name.clone(), format!("{:?}", style.flow_direction))),
                        _ => None,
                    })
                    .unwrap_or_else(|| (String::new(), "Down (default)".to_string()));
                records.extend([
                    block.name.clone(),
                    handle.to_string(),
                    table.block_name.clone(),
                    style_name,
                    flow_direction,
                    table.insertion_point.x.to_string(),
                    table.insertion_point.y.to_string(),
                    table.insertion_point.z.to_string(),
                    table.horizontal_direction.x.to_string(),
                    table.horizontal_direction.y.to_string(),
                    table.horizontal_direction.z.to_string(),
                    table.normal.x.to_string(),
                    table.normal.y.to_string(),
                    table.normal.z.to_string(),
                    table.rows.len().to_string(),
                    table.columns.len().to_string(),
                    row_heights,
                    column_widths,
                    total_width.to_string(),
                    total_height.to_string(),
                ]);
            }
        }
        records
    })
}

#[wasm_bindgen]
pub fn pending_add_font_resource(name: String, bytes: Vec<u8>, encoding: String) {
    PENDING_FONT_FILES.with(|slot| {
        let mut files = slot.borrow_mut();
        files.retain(|(existing, _, _)| !existing.eq_ignore_ascii_case(&name));
        files.push((name, bytes, encoding));
    });
}

#[wasm_bindgen]
pub fn pending_add_font_alias(alias: String, target: String) {
    PENDING_FONT_ALIASES.with(|slot| {
        let mut aliases = slot.borrow_mut();
        aliases.retain(|(existing, _)| !existing.eq_ignore_ascii_case(&alias));
        aliases.push((alias, target));
    });
}

/// Compile the parsed document after all requested SHX resources are registered.
#[wasm_bindgen]
pub fn compile_pending_document() -> Result<usize, JsValue> {
    let document = PENDING_DOCUMENT.with(|slot| slot.borrow_mut().take())
        .ok_or_else(|| js_error("没有可编译的图纸，请重新打开文件"))?;
    let mut options = CompileOptions::default();
    options.max_vertices = Some(500_000);
    PENDING_FONT_FILES.with(|slot| {
        for (name, bytes, encoding) in slot.borrow().iter() {
            options.font_files.push((name.clone(), bytes.clone()));
            if !encoding.is_empty() { options.font_encodings.push((name.clone(), encoding.clone())); }
        }
    });
    PENDING_FONT_ALIASES.with(|slot| {
        for (alias, target) in slot.borrow().iter() {
            options.font_aliases.push((alias.clone(), target.clone()));
            if let Some((_, encoding)) = options.font_encodings.iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(target)).cloned() {
                if !encoding.is_empty() { options.font_encodings.push((alias.clone(), encoding)); }
            }
        }
    });
    let scene = compile(&document, &options);
    let primitive_count = scene.strokes.len() + scene.fills.len()
        + scene.glyphs.len() + scene.pictures.len();
    PENDING_COMPILED.with(|slot| *slot.borrow_mut() = Some((document, options, scene)));
    Ok(primitive_count)
}

#[wasm_bindgen]
pub fn pending_font_resource_report() -> Vec<String> {
    const SAMPLE: &str = "图层颜色白色黄色蓝色洋红";
    PENDING_FONT_FILES.with(|slot| slot.borrow().iter().flat_map(|(name, bytes, encoding)| {
        let enc = if encoding.is_empty() { "gbk" } else { encoding.as_str() };
        let parsed = acadrust::render::inspect_shx_font(bytes, enc, SAMPLE);
        let (shapes, hits, status) = match parsed {
            Some((shapes, hits)) => (shapes, hits, "parsed"),
            None => (0, 0, "parse-failed"),
        };
        [name.clone(), bytes.len().to_string(), shapes.to_string(), hits.to_string(), status.to_string()]
    }).collect())
}


/// Export the compiled display list for the browser's Three.js renderer.
/// Geometry stays vector-based; SHX glyph outlines are already present as strokes.
#[wasm_bindgen]
pub fn compiled_scene_json() -> Result<String, JsValue> {
    PENDING_COMPILED.with(|slot| {
        let borrowed = slot.borrow();
        let (_, _, scene) = borrowed.as_ref()
            .ok_or_else(|| js_error("没有已编译的图形，请重新打开文件"))?;
        let strokes: Vec<_> = scene.strokes.iter().filter(|s| s.points.len() >= 2).map(|s| {
            serde_json::json!({
                "layer": s.style.layer,
                "points": s.points.iter().map(|p| [p.x, p.y, p.z]).collect::<Vec<_>>(),
                "closed": s.closed,
                "rgb": if s.style.aci7 { [255, 255, 255] } else { s.style.rgb },
                "opacity": s.style.opacity,
                "lineweight": s.style.lineweight_mm,
                "cosmetic": s.style.cosmetic
            })
        }).collect();
        let fills: Vec<_> = scene.fills.iter().filter(|f| !f.triangles.is_empty()).map(|f| {
            serde_json::json!({
                "layer": f.style.layer,
                "points": f.triangles.iter().map(|p| [p.x, p.y, p.z]).collect::<Vec<_>>(),
                "rgb": if f.style.aci7 { [255, 255, 255] } else { f.style.rgb },
                "vertex_rgb": f.vertex_rgb,
                "opacity": f.style.opacity,
                "background": f.background
            })
        }).collect();
        let glyphs: Vec<_> = scene.glyphs.iter().map(|g| {
            serde_json::json!({
                "text": g.text,
                "anchor": [g.anchor.x, g.anchor.y, g.anchor.z],
                "axis_x": [g.axis_x.x, g.axis_x.y, g.axis_x.z],
                "axis_y": [g.axis_y.x, g.axis_y.y, g.axis_y.z],
                "height": g.height,
                "width_factor": g.width_factor,
                "horizontal": g.horizontal,
                "vertical": g.vertical,
                "oblique": g.oblique,
                "backward": g.backward,
                "upside_down": g.upside_down,
                "rotation": g.rotation,
                "normal": [g.normal.x, g.normal.y, g.normal.z],
                "font": g.font,
                "font_path": g.font_path.to_string_lossy(),
                "source_handle": format!("{:X}", g.source.handle.value()),
                "insert_path": g.source.insert_path.iter().map(|h| format!("{:X}", h.value())).collect::<Vec<_>>(),
                "rgb": if g.aci7 { [255, 255, 255] } else { g.rgb },
                "opacity": g.opacity
            })
        }).collect();
        let fonts: Vec<_> = scene.fonts.iter().map(|(name, bytes)| {
            serde_json::json!({
                "name": name,
                "bytes": bytes.as_ref()
            })
        }).collect();
        let bounds = scene.bounds_min_max().map(|(a,b)| {
            serde_json::json!({"min":[a.x,a.y,a.z],"max":[b.x,b.y,b.z]})
        });
        serde_json::to_string(&serde_json::json!({
            "strokes": strokes,
            "fills": fills,
            "glyphs": glyphs,
            "fonts": fonts,
            "bounds": bounds,
            "model_lineweight_px_per_mm": scene.model_lineweight_px_per_mm,
            "stats": {
                "strokes": scene.strokes.len(),
                "fills": scene.fills.len(),
                "glyphs": scene.glyphs.len(),
                "pictures": scene.pictures.len(),
                "fallbacks": scene.fallbacks.len(),
                "skipped": scene.skipped.len()
            }
        })).map_err(js_error)
    })
}

/// Initialize WebGL2 and upload an already-compiled scene to the canvas.
#[wasm_bindgen]
pub async fn create_viewer_from_compiled(canvas: HtmlCanvasElement) -> Result<Viewer, JsValue> {
    let (document, options, scene) = PENDING_COMPILED.with(|slot| slot.borrow_mut().take())
        .ok_or_else(|| js_error("没有已编译的图形，请重新打开文件"))?;
    Viewer::from_parts(canvas, document, options, scene).await
}

/// Backwards-compatible combined entry point.
#[wasm_bindgen]
pub async fn create_viewer_from_parsed(canvas: HtmlCanvasElement) -> Result<Viewer, JsValue> {
    compile_pending_document()?;
    create_viewer_from_compiled(canvas).await
}

/// Create a persistent viewer from a DWG or DXF byte buffer, selected by file name.
#[wasm_bindgen]
pub async fn create_viewer_from_file(
    canvas: HtmlCanvasElement,
    bytes: Vec<u8>,
    file_name: String,
) -> Result<Viewer, JsValue> {
    Viewer::create_inner_named(canvas, bytes, file_name).await
}

