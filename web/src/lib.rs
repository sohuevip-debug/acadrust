use std::io::Cursor;

use acadrust::objects::ObjectType;
use acadrust::render::{
    compile, CompileOptions, DisplaySpace, Renderer, RendererConfig, Scene, StandardVisualStyle,
    View, VisualStyleRequest,
};
use acadrust::io::import::{ColladaImporter, FbxImporter, GltfImporter, ObjImporter, StlImporter};
use acadrust::{CadDocument, DwgReader, Vector3};
use wasm_bindgen::prelude::*;
use web_sys::HtmlCanvasElement;

mod gizmo;

pub use gizmo::ViewCube;

fn js_error(error: impl std::fmt::Display) -> JsValue {
    JsValue::from_str(&error.to_string())
}

fn is_external_block(document: &CadDocument, block_name: &str) -> bool {
    document.block_records.get(block_name).is_some_and(|record| {
        record.flags.is_xref || record.flags.is_xref_overlay || record.flags.is_external || !record.xref_path.is_empty()
    })
}

/// Check whether a block contains supported 3D geometry, following nested INSERTs.
fn block_contains_3d_geometry(
    document: &CadDocument,
    block_name: &str,
    visited: &mut Vec<String>,
) -> bool {
    if visited.len() >= 64 || visited.iter().any(|name| name.eq_ignore_ascii_case(block_name)) {
        return false;
    }
    let Some(record) = document.block_records.get(block_name) else { return false; };
    let handles = record.entity_handles.clone();
    visited.push(block_name.to_string());
    let found = handles.iter().any(|handle| {
        let Some(entity) = document.get_entity(*handle) else { return false; };
        match entity {
            acadrust::EntityType::Solid3D(_)
            | acadrust::EntityType::Region(_)
            | acadrust::EntityType::Body(_)
            | acadrust::EntityType::Surface(_)
            | acadrust::EntityType::Mesh(_)
            | acadrust::EntityType::Face3D(_)
            | acadrust::EntityType::Polyline3D(_)
            | acadrust::EntityType::PolyfaceMesh(_)
            | acadrust::EntityType::PolygonMesh(_)
            | acadrust::EntityType::Helix(_) => true,
            acadrust::EntityType::Insert(insert) => {
                let child_name = insert.block_name.clone();
                !is_external_block(document, &child_name)
                    && block_contains_3d_geometry(document, &child_name, visited)
            }
            _ => false,
        }
    });
    visited.pop();
    found
}

fn count_assembly_children(
    document: &CadDocument,
    block_name: &str,
    ancestors: &[String],
) -> usize {
    let Some(record) = document.block_records.get(block_name) else { return 0; };
    record.entity_handles.iter().filter(|handle| {
        let Some(acadrust::EntityType::Insert(insert)) = document.get_entity(**handle) else { return false; };
        let child_name = insert.block_name.clone();
        let cycle = ancestors.iter().any(|name| name.eq_ignore_ascii_case(&child_name));
        is_external_block(document, &child_name)
            || cycle
            || block_contains_3d_geometry(document, &child_name, &mut ancestors.to_vec())
    }).count()
}

/// Append only nested INSERTs whose target blocks contain supported 3D geometry.
fn append_assembly_nodes(
    document: &CadDocument,
    block_name: &str,
    depth: usize,
    ancestors: &mut Vec<String>,
    output: &mut Vec<String>,
) {
    if depth > 32 || output.len() >= 50_000 { return; }
    let Some(record) = document.block_records.get(block_name) else { return; };
    let handles = record.entity_handles.clone();
    for handle in handles {
        if output.len() >= 50_000 { break; }
        let Some(acadrust::EntityType::Insert(insert)) = document.get_entity(handle) else { continue; };
        let name = insert.block_name.clone();
        let external = is_external_block(document, &name);
        let cycle = ancestors.iter().any(|item| item.eq_ignore_ascii_case(&name));
        if !external && !cycle && !block_contains_3d_geometry(document, &name, &mut ancestors.clone()) {
            continue;
        }
        let mut next_ancestors = ancestors.clone();
        next_ancestors.push(name.clone());
        let child_count = count_assembly_children(document, &name, &next_ancestors);
        let state = if external { "external" } else if cycle { "cycle" } else { "normal" };
        output.extend([depth.to_string(), name.clone(), handle.to_string(), child_count.to_string(), state.to_string()]);
        if !external && !cycle && child_count > 0 && depth < 32 {
            ancestors.push(name);
            append_assembly_nodes(document, &insert.block_name, depth + 1, ancestors, output);
            ancestors.pop();
        }
    }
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

    /// Turntable orbit, in radians. Positive yaw moves the camera from +X
    /// toward +Y. Positive pitch lowers a front camera toward the bottom view.
    pub fn orbit(&mut self, yaw: f64, pitch: f64) -> Result<(), JsValue> {
        if !yaw.is_finite() || !pitch.is_finite() {
            return Err(js_error("orbit angles must be finite"));
        }
        self.view.orbit(yaw, pitch);
        self.render()
    }

    /// Snap the camera onto a direction and clear the roll.
    pub fn set_view_direction(&mut self, x: f64, y: f64, z: f64) -> Result<(), JsValue> {
        self.set_oriented(x, y, z, 0.0)
    }

    /// Set the direction and roll without moving the target.
    pub fn set_oriented(&mut self, x: f64, y: f64, z: f64, twist: f64) -> Result<(), JsValue> {
        if !x.is_finite() || !y.is_finite() || !z.is_finite() || !twist.is_finite() {
            return Err(js_error("view orientation must be finite"));
        }
        let direction = Vector3::new(x, y, z);
        if direction.length_squared() <= 1e-18 {
            return Err(js_error("view direction must be non-zero"));
        }
        self.view.direction = direction.normalize();
        self.view.twist = twist;
        self.render()
    }

    /// Direction, twist, screen-right, and screen-up. Ten finite numbers.
    pub fn orientation(&self) -> Vec<f64> {
        let (right, up, direction) = self.view.basis();
        vec![
            direction.x,
            direction.y,
            direction.z,
            self.view.twist,
            right.x,
            right.y,
            right.z,
            up.x,
            up.y,
            up.z,
        ]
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

    /// True only when model space contains supported 3D geometry, including
    /// geometry nested inside ordinary block references.
    pub fn has_3d_geometry(&self) -> bool {
        let Some(model) = self.document.block_records.iter().find(|r| r.is_model_space()) else { return false; };
        let roots = model.entity_handles.clone();
        roots.iter().any(|handle| {
            let Some(entity) = self.document.get_entity(*handle) else { return false; };
            match entity {
                acadrust::EntityType::Solid3D(_)
                | acadrust::EntityType::Region(_)
                | acadrust::EntityType::Body(_)
                | acadrust::EntityType::Surface(_)
                | acadrust::EntityType::Mesh(_)
                | acadrust::EntityType::Face3D(_)
                | acadrust::EntityType::Polyline3D(_)
                | acadrust::EntityType::PolyfaceMesh(_)
                | acadrust::EntityType::PolygonMesh(_)
                | acadrust::EntityType::Helix(_) => true,
                acadrust::EntityType::Insert(insert) => {
                    let name = insert.block_name.clone();
                    let external = self.document.block_records.get(&name).is_some_and(|r| {
                        r.flags.is_xref || r.flags.is_xref_overlay || r.flags.is_external || !r.xref_path.is_empty()
                    });
                    !external && block_contains_3d_geometry(&self.document, &name, &mut Vec::new())
                }
                _ => false,
            }
        })
    }

    /// Model-space INSERT hierarchy containing supported 3D geometry only.
    /// Each row contains depth, block name, INSERT handle, child count, and state.
    pub fn assembly_tree(&self) -> Vec<String> {
        if !self.has_3d_geometry() { return Vec::new(); }
        let Some(model) = self.document.block_records.iter().find(|r| r.is_model_space()) else { return Vec::new(); };
        let roots = model.entity_handles.clone();
        let mut output = Vec::new();
        for handle in roots {
            let Some(acadrust::EntityType::Insert(insert)) = self.document.get_entity(handle) else { continue; };
            let name = insert.block_name.clone();
            let external = is_external_block(&self.document, &name);
            if !external && !block_contains_3d_geometry(&self.document, &name, &mut Vec::new()) {
                continue;
            }
            let child_count = count_assembly_children(&self.document, &name, &[name.clone()]);
            output.extend(["0".to_string(), name.clone(), handle.to_string(), child_count.to_string(),
                if external { "external".to_string() } else { "normal".to_string() }]);
            if !external && child_count > 0 {
                append_assembly_nodes(&self.document, &name, 1, &mut vec![name], &mut output);
            }
            if output.len() >= 50_000 { break; }
        }
        output
    }

    /// Select an entity by handle from the 3D assembly browser.
    pub fn select_entity_by_handle(&mut self, handle_text: String) -> Result<(), JsValue> {
        let raw = handle_text.trim().trim_start_matches("0x").trim_start_matches("0X");
        let value = u64::from_str_radix(raw, 16).map_err(|_| js_error(format!("invalid entity handle: {handle_text}")))?;
        let handle = acadrust::Handle::new(value);
        if self.document.get_entity(handle).is_none() { return Err(js_error(format!("entity not found: {handle_text}"))); }
        self.renderer.set_selection(Some(handle));
        if let Some((min, max)) = self.scene.bounds_for_handle(handle) {
            self.view.frame_bounds(min, max, self.config.width, self.config.height);
        }
        self.refresh_selection()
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
    pub fn layer_visibility(&self) -> Vec<bool> {
        self.document.layers.iter().map(|layer| layer.is_visible()).collect()
    }

    /// Whether each layer is explicitly turned off (independent of frozen state).
    pub fn layer_off(&self) -> Vec<bool> {
        self.document.layers.iter().map(|layer| layer.is_off()).collect()
    }

    /// Set the explicit frozen state without changing the off/on state.
    pub fn set_layer_frozen(&mut self, name: String, frozen: bool) -> Result<(), JsValue> {
        let layer = self.document.layers.get_mut(&name)
            .ok_or_else(|| js_error(format!("unknown layer: {name}")))?;
        if frozen {
            layer.freeze();
        } else {
            layer.thaw();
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
    pub fn layer_frozen(&self) -> Vec<bool> {
        self.document.layers.iter().map(|layer| layer.is_frozen()).collect()
    }

    /// Whether each layer is locked. Locking does not hide a layer.
    /// The order matches layer_names().
    pub fn layer_locked(&self) -> Vec<bool> {
        self.document.layers.iter().map(|layer| layer.is_locked()).collect()
    }

    /// Turn a layer on or off, preserving its independent frozen/locked state.
    pub fn set_layer_visibility(&mut self, name: String, visible: bool) -> Result<(), JsValue> {
        let layer = self.document.layers.get_mut(&name)
            .ok_or_else(|| js_error(format!("unknown layer: {name}")))?;
        if visible {
            layer.turn_on();
        } else {
            layer.turn_off();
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
        self.renderer.set_selection(handle);
        self.refresh_selection()?;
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

    /// Clear the selection and redraw.
    pub fn clear_selection(&mut self) -> Result<(), JsValue> {
        self.renderer.clear_selection();
        self.refresh_selection()?;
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
        self.renderer.prepare(
            &self.device,
            &self.queue,
            &self.scene,
            &self.view,
            (self.config.width, self.config.height),
        );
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
        let is_3d_model = !matches!(extension.as_str(), "dwg" | "dxf");
        let document = match extension.as_str() {
            "dxf" => {
                let reader = acadrust::DxfReader::from_reader(Cursor::new(bytes))
                    .map_err(js_error)?;
                reader.read().map_err(js_error)?
            },
            "dwg" => DwgReader::from_stream(Cursor::new(bytes))
                .read()
                .map_err(js_error)?,
            "stl" => StlImporter::from_bytes(bytes).import().map_err(js_error)?,
            "dae" => ColladaImporter::from_bytes(bytes).import().map_err(js_error)?,
            "obj" => ObjImporter::from_bytes(bytes).import().map_err(js_error)?,
            "gltf" | "glb" => GltfImporter::from_bytes(bytes).import().map_err(js_error)?,
            "fbx" => FbxImporter::from_bytes(bytes).import().map_err(js_error)?,
            _ => return Err(js_error(format!(
                "unsupported format: .{extension}; supported 3D formats are STL, DAE, OBJ, glTF/GLB and FBX"
            ))),
        };
        let options = CompileOptions::default();
        // DWG/DXF always start in plan view. Imported mesh formats start in
        // an isometric camera; the file extension, not a UI mode switch,
        // determines the viewing workflow.
        let scene = compile(&document, &options);
        let mut viewer = Self::from_parts(canvas, document, options, scene).await?;
        if is_3d_model {
            viewer.view.direction = Vector3::new(1.0, -1.0, 1.0).normalize();
            viewer.view.frame(&viewer.scene, viewer.config.width, viewer.config.height);
            viewer.render()?;
        }
        Ok(viewer)
    }

    async fn from_parts(
        canvas: HtmlCanvasElement,
        document: CadDocument,
        options: CompileOptions,
        scene: Scene,
    ) -> Result<Viewer, JsValue> {
        let width = canvas.width().max(1);
        let height = canvas.height().max(1);
        let view = View::zoom_extents(&scene, width, height);
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let surface: wgpu::Surface<'static> = instance
            .create_surface(wgpu::SurfaceTarget::Canvas(canvas.clone()))
            .map_err(js_error)?;
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                compatible_surface: Some(&surface),
                ..Default::default()
            })
            .await
            .map_err(js_error)?;
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor::default())
            .await
            .map_err(js_error)?;
        let config = surface
            .get_default_config(&adapter, width, height)
            .ok_or_else(|| js_error("the adapter has no compatible canvas format"))?;
        surface.configure(&device, &config);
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
        renderer.resize(&device, width, height);
        renderer.prepare(&device, &queue, &scene, &view, (width, height));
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

/// Create a persistent viewer from a DWG or DXF byte buffer, selected by file name.
#[wasm_bindgen]
pub async fn create_viewer_from_file(
    canvas: HtmlCanvasElement,
    bytes: Vec<u8>,
    file_name: String,
) -> Result<Viewer, JsValue> {
    Viewer::create_inner_named(canvas, bytes, file_name).await
}

