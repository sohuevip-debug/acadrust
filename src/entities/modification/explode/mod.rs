//! Entity explosion — decompose complex entities into simpler primitives.
//!
//! The [`EntityType::explode`] method breaks a compound entity into its
//! constituent parts (e.g. a polyline into individual line/arc segments).
//!
//! Returned entities carry [`Handle::NULL`]; callers must assign valid
//! handles before inserting them into a document.  The convenience method
//! [`CadDocument::explode_entity`](crate::document::CadDocument::explode_entity)
//! does this automatically.

use std::f64::consts::PI;

use crate::entities::*;
use crate::tables::DimStyle;
use crate::objects::{TableFlowDirection, TableStyle};
use crate::types::{Handle, Matrix3, Vector2, Vector3};

// ============================================================================
// Helpers
// ============================================================================

/// Create a new [`EntityCommon`] that inherits visual properties from *source*
/// but has [`Handle::NULL`] (the caller must allocate a real handle later).
pub(crate) fn inherit_common(source: &EntityCommon) -> EntityCommon {
    EntityCommon {
        handle: Handle::NULL,
        layer: source.layer.clone(),
        layer_handle: source.layer_handle,
        color: source.color,
        line_weight: source.line_weight,
        linetype: source.linetype.clone(),
        linetype_scale: source.linetype_scale,
        transparency: source.transparency,
        color_name: source.color_name.clone(),
        color_book_handle: source.color_book_handle,
        linetype_handle: source.linetype_handle,
        full_visual_style_handle: source.full_visual_style_handle,
        face_visual_style_handle: source.face_visual_style_handle,
        edge_visual_style_handle: source.edge_visual_style_handle,
        material_flags: source.material_flags,
        material_handle: source.material_handle,
        shadow_flags: source.shadow_flags,
        plotstyle_flags: source.plotstyle_flags,
        plotstyle_handle: source.plotstyle_handle,
        entity_mode: source.entity_mode,
        invisible: source.invisible,
        owner_handle: source.owner_handle,
        ..EntityCommon::new()
    }
}

/// Normalize an angle into the range [0, 2π).
fn normalize_angle(a: f64) -> f64 {
    let mut a = a % (2.0 * PI);
    if a < 0.0 {
        a += 2.0 * PI;
    }
    a
}

/// Given two 2-D points and a DXF *bulge* value, produce an [`Arc`] entity.
///
/// `elevation` is the Z coordinate shared by both points (OCS).
fn arc_from_bulge(
    p1x: f64,
    p1y: f64,
    p2x: f64,
    p2y: f64,
    bulge: f64,
    elevation: f64,
    thickness: f64,
    normal: Vector3,
    common: &EntityCommon,
) -> EntityType {
    let dx = p2x - p1x;
    let dy = p2y - p1y;
    let d = (dx * dx + dy * dy).sqrt();

    if d < 1e-10 {
        // Degenerate segment — return a point instead.
        return EntityType::Point(Point {
            common: inherit_common(common),
            location: Vector3::new(p1x, p1y, elevation),
            thickness,
            normal,
            x_axis_angle: 0.0,
        });
    }

    let b_sq = bulge * bulge;
    let radius = d * (1.0 + b_sq) / (4.0 * bulge.abs());

    // Perpendicular signed offset from midpoint to centre.
    let perp_offset = d * (1.0 - b_sq) / (4.0 * bulge);
    let mx = (p1x + p2x) / 2.0;
    let my = (p1y + p2y) / 2.0;
    // Left-perpendicular of chord direction.
    let px = -dy / d;
    let py = dx / d;
    let cx = mx + px * perp_offset;
    let cy = my + py * perp_offset;

    let angle_p1 = (p1y - cy).atan2(p1x - cx);
    let angle_p2 = (p2y - cy).atan2(p2x - cx);

    // DXF arcs always run CCW from start_angle to end_angle.
    let (sa, ea) = if bulge > 0.0 {
        (angle_p1, angle_p2)
    } else {
        (angle_p2, angle_p1)
    };

    EntityType::Arc(Arc {
        common: inherit_common(common),
        center: Vector3::new(cx, cy, elevation),
        radius: radius.abs(),
        start_angle: normalize_angle(sa),
        end_angle: normalize_angle(ea),
        thickness,
        normal,
    })
}

/// Build a [`Line`] entity between two 3-D points.
fn line_entity(
    start: Vector3,
    end: Vector3,
    thickness: f64,
    normal: Vector3,
    common: &EntityCommon,
) -> EntityType {
    EntityType::Line(Line {
        common: inherit_common(common),
        start,
        end,
        thickness,
        normal,
    })
}

fn arrow_solid(
    tip: Vector3,
    toward: Vector3,
    size: f64,
    half_width: f64,
    common: &EntityCommon,
    normal: Vector3,
) -> EntityType {
    let direction = (toward - tip).normalize();
    if direction.length_squared() <= 1e-20 || size <= 0.0 {
        return EntityType::Solid(Solid::triangle(tip, tip, tip));
    }
    let side = normal.normalize().cross(&direction).normalize() * half_width;
    let base = tip + direction * size;
    let mut solid = Solid::triangle(tip, base + side, base - side);
    solid.common = inherit_common(common);
    EntityType::Solid(solid)
}

fn dimension_arrow(
    tip: Vector3,
    toward: Vector3,
    size: f64,
    common: &EntityCommon,
    normal: Vector3,
) -> EntityType {
    arrow_solid(tip, toward, size, size * 0.28, common, normal)
}

fn dimension_style_arrow(
    tip: Vector3,
    toward: Vector3,
    size: f64,
    common: &EntityCommon,
    normal: Vector3,
) -> EntityType {
    // ACAD's default closed arrow is one third of its length wide.
    arrow_solid(tip, toward, size, size / 6.0, common, normal)
}

fn dimension_attachment(attachment: AttachmentPointType) -> AttachmentPoint {
    match attachment {
        AttachmentPointType::TopLeft => AttachmentPoint::TopLeft,
        AttachmentPointType::TopCenter => AttachmentPoint::TopCenter,
        AttachmentPointType::TopRight => AttachmentPoint::TopRight,
        AttachmentPointType::MiddleLeft => AttachmentPoint::MiddleLeft,
        AttachmentPointType::MiddleCenter => AttachmentPoint::MiddleCenter,
        AttachmentPointType::MiddleRight => AttachmentPoint::MiddleRight,
        AttachmentPointType::BottomLeft => AttachmentPoint::BottomLeft,
        AttachmentPointType::BottomCenter => AttachmentPoint::BottomCenter,
        AttachmentPointType::BottomRight => AttachmentPoint::BottomRight,
    }
}

fn dimension_mtext(
    base: &DimensionBase,
    value: String,
    style: Option<&DimStyle>,
    insertion_point: Vector3,
) -> EntityType {
    let height = style
        .map(|style| (style.dimtxt * style.dimscale).abs())
        .filter(|height| height.is_finite() && *height > 0.0)
        .unwrap_or(2.5);
    let value = if value.starts_with("\\A") {
        value
    } else {
        // DIMENSION EXPLODE writes dimension text as MTEXT with the standard
        // vertical alignment control code.  Keeping it in the value also
        // preserves the behavior when this detached entity is written to DXF.
        format!("\\A1;{value}")
    };
    let mut text = MText::with_value(value, insertion_point)
        .with_height(height)
        .with_width(0.0);
    text.common = inherit_common(&base.common);
    text.style = style
        .map(|style| style.dimtxsty.clone())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| base.style_name.clone());
    text.rotation = base.text_rotation;
    text.normal = base.normal;
    text.attachment_point = dimension_attachment(base.attachment_point);
    EntityType::MText(Box::new(text))
}

// ============================================================================
// Per-entity explode functions
// ============================================================================

mod dimensions;
mod hatch;
mod leaders;
mod meshes;
mod modeler;
mod primitives;
mod text;

pub(crate) use dimensions::explode_dimension_with_style;
use dimensions::*;
pub(crate) use hatch::hatch_area;
pub(crate) use hatch::{explode_hatch_bounded, MAX_HATCH_PATTERN_LINES};
use leaders::*;
use meshes::*;
use modeler::*;
use primitives::*;
pub(crate) use primitives::{nurbs_points, spline_points};
use text::*;

fn explode_mline(mline: &MLine) -> Vec<EntityType> {
    // Context-free entities do not carry their MLINESTYLE definition.  Keep
    // Standard's two canonical offsets here; the document-aware API resolves
    // custom style objects and their element colors.
    let n = mline.vertices.len();
    if n < 2 {
        return Vec::new();
    }

    let offsets =
        if mline.style_name.eq_ignore_ascii_case("Standard") && mline.style_element_count >= 2 {
            vec![0.5 * mline.scale_factor, -0.5 * mline.scale_factor]
        } else {
            vec![0.0]
        };
    let mut result = Vec::with_capacity((n - 1) * offsets.len());
    for offset in offsets {
        for i in 0..n - 1 {
            let a = &mline.vertices[i];
            let b = &mline.vertices[i + 1];
            let start = a.position + a.miter.normalize() * offset;
            let end = b.position + b.miter.normalize() * offset;
            result.push(line_entity(start, end, 0.0, mline.normal, &mline.common));
        }
    }

    // Close if the MLine is closed.
    if mline.flags.contains(MLineFlags::CLOSED) && n > 2 {
        let offsets = if mline.style_name.eq_ignore_ascii_case("Standard")
            && mline.style_element_count >= 2
        {
            vec![0.5 * mline.scale_factor, -0.5 * mline.scale_factor]
        } else {
            vec![0.0]
        };
        for offset in offsets {
            result.push(line_entity(
                mline.vertices[n - 1].position + mline.vertices[n - 1].miter.normalize() * offset,
                mline.vertices[0].position + mline.vertices[0].miter.normalize() * offset,
                0.0,
                mline.normal,
                &mline.common,
            ));
        }
    }

    result
}

fn explode_wipeout(wipeout: &Wipeout) -> Vec<EntityType> {
    let mut points = if wipeout.is_rectangular() {
        wipeout.corners().to_vec()
    } else {
        wipeout.world_boundary_vertices()
    };
    if points.len() < 2 {
        return Vec::new();
    }
    let mut result = Vec::with_capacity(points.len());
    points.push(points[0]);
    for pair in points.windows(2) {
        result.push(line_entity(
            pair[0],
            pair[1],
            0.0,
            Vector3::UNIT_Z,
            &wipeout.common,
        ));
    }
    result
}


/// Build a table edge using the first style in the cell -> row -> column ->
/// table cascade that actually stores this edge. Border overrides remain
/// independent: unspecified color/weight/visibility inherit the table entity.
fn table_border_lines(
    start: Vector3,
    end: Vector3,
    normal: Vector3,
    common: &EntityCommon,
    styles: &[Option<&CellStyle>; 4],
    edge: CellEdgeFlags,
) -> Vec<EntityType> {
    let border = styles.iter().flatten().find_map(|style| {
        if style.applied_border_edges.contains(edge) {
            Some(match edge {
                CellEdgeFlags::TOP => &style.top_border,
                CellEdgeFlags::RIGHT => &style.right_border,
                CellEdgeFlags::BOTTOM => &style.bottom_border,
                CellEdgeFlags::LEFT => &style.left_border,
                _ => return None,
            })
        } else {
            None
        }
    });
    let Some(border) = border else {
        return vec![line_entity(start, end, 0.0, normal, common)];
    };
    if border.override_flags.contains(BorderPropertyFlags::INVISIBILITY) && border.invisible {
        return Vec::new();
    }
    let mut line = line_entity(start, end, 0.0, normal, common);
    if let EntityType::Line(ref mut entity) = line {
        if border.override_flags.contains(BorderPropertyFlags::COLOR) {
            entity.common.color = border.color;
        }
        if border.override_flags.contains(BorderPropertyFlags::LINE_WEIGHT) {
            entity.common.line_weight = border.line_weight;
        }
        if border.override_flags.contains(BorderPropertyFlags::LINE_TYPE) {
            entity.common.linetype_handle = border.line_type_handle;
        }
    }
    if border.border_type == BorderType::Double
        && border.override_flags.contains(BorderPropertyFlags::DOUBLE_LINE_SPACING)
        && border.double_spacing.is_finite()
        && border.double_spacing > 0.0
    {
        let tangent = (end - start).normalize();
        let offset = normal.normalize().cross(&tangent).normalize()
            * (border.double_spacing * 0.5);
        let mut first = line_entity(start + offset, end + offset, 0.0, normal, common);
        let mut second = line_entity(start - offset, end - offset, 0.0, normal, common);
        for candidate in [&mut first, &mut second] {
            if let EntityType::Line(entity) = candidate {
                if border.override_flags.contains(BorderPropertyFlags::COLOR) {
                    entity.common.color = border.color;
                }
                if border.override_flags.contains(BorderPropertyFlags::LINE_WEIGHT) {
                    entity.common.line_weight = border.line_weight;
                }
                if border.override_flags.contains(BorderPropertyFlags::LINE_TYPE) {
                    entity.common.linetype_handle = border.line_type_handle;
                }
            }
        }
        return vec![first, second];
    }
    vec![line]
}

fn explode_table(table: &Table) -> Vec<EntityType> {
    explode_table_with_direction(table, TableFlowDirection::Down)
}

/// Explode a table using its owning TABLESTYLE flow direction. AutoCAD uses
/// the upper-left insertion point for Down tables and the lower-left point for
/// Up tables; treating both as Down shifts bottom-up tables into other drawing
/// geometry.
pub fn explode_table_with_style(table: &Table, style: Option<&TableStyle>) -> Vec<EntityType> {
    let direction = style.map(|style| style.flow_direction).unwrap_or_default();
    explode_table_with_direction(table, direction)
}

fn explode_table_with_direction(
    table: &Table,
    flow_direction: TableFlowDirection,
) -> Vec<EntityType> {
    if table.rows.is_empty() || table.columns.is_empty() {
        return Vec::new();
    }
    let flows_up = flow_direction == TableFlowDirection::Up;
    let row_sign = if flows_up { 1.0 } else { -1.0 };
    let normal = if table.normal.length_squared() > 1e-20 {
        table.normal.normalize()
    } else {
        Vector3::UNIT_Z
    };
    let horizontal = if table.horizontal_direction.length_squared() > 1e-20 {
        table.horizontal_direction.normalize()
    } else {
        Vector3::UNIT_X
    };
    let vertical = normal.cross(&horizontal).normalize();
    let origin = table.insertion_point;
    let x: Vec<f64> = std::iter::once(0.0)
        .chain(table.columns.iter().scan(0.0, |sum, column| {
            *sum += column.width;
            Some(*sum)
        }))
        .collect();
    let y: Vec<f64> = std::iter::once(0.0)
        .chain(table.rows.iter().scan(0.0, |sum, row| {
            *sum += row.height;
            Some(*sum)
        }))
        .collect();
    // Down tables start at the upper-left; Up tables start at the lower-left.
    let point = |u: f64, v: f64| origin + horizontal * u + vertical * (row_sign * v);
    let merged = table.canonical_merged_ranges();
    let mut result = Vec::new();

    // Paint cell backgrounds before grid lines and text. Resolve the
    // background override from the most specific available cell/row/column
    // style, then the table base style. Merged cells receive one fill.
    let base_x = origin.dot(&horizontal);
    let base_y = origin.dot(&vertical);
    for (row_index, row) in table.rows.iter().enumerate() {
        for (column_index, cell) in row.cells.iter().enumerate().take(table.columns.len()) {
            let range = merged.iter().find(|range| range.contains(row_index, column_index));
            if range.is_some_and(|range| range.top_row != row_index || range.left_col != column_index) {
                continue;
            }
            let row_end = range.map(|range| range.bottom_row.min(table.rows.len() - 1)).unwrap_or(row_index);
            let column_end = range.map(|range| range.right_col.min(table.columns.len() - 1)).unwrap_or(column_index);
            let style = [
                cell.style.as_ref(),
                row.style.as_ref(),
                table.columns.get(column_index).and_then(|column| column.style.as_ref()),
                table.base_style.as_ref(),
            ]
            .into_iter()
            .flatten()
            .find(|style| {
                style.fill_enabled
                    && style.sets(CellStylePropertyFlags::BACKGROUND_COLOR)
            });
            let Some(style) = style else { continue; };
            let mut hatch = Hatch::solid();
            hatch.common = inherit_common(&table.common);
            hatch.common.color = style.background_color;
            hatch.normal = normal;
            hatch.elevation = origin.dot(&normal);
            let mut boundary = BoundaryPath::external();
            let bottom = if flows_up { y[row_index] } else { -y[row_end + 1] };
            let top = if flows_up { y[row_end + 1] } else { -y[row_index] };
            boundary.add_edge(BoundaryEdge::Polyline(PolylineEdge::new(
                vec![
                    Vector2::new(base_x + x[column_index], base_y + bottom),
                    Vector2::new(base_x + x[column_end + 1], base_y + bottom),
                    Vector2::new(base_x + x[column_end + 1], base_y + top),
                    Vector2::new(base_x + x[column_index], base_y + top),
                ],
                true,
            )));
            hatch.add_path(boundary);
            result.push(EntityType::Hatch(Box::new(hatch)));
        }
    }

    // Draw each shared edge once, applying the owning cell's border
    // overrides. Merged cells suppress only their covered internal edges.
    for boundary in 0..x.len() {
        for row_index in 0..table.rows.len() {
            let inside_merge = boundary > 0
                && boundary < table.columns.len()
                && merged.iter().any(|range| {
                    row_index >= range.top_row
                        && row_index <= range.bottom_row
                        && range.left_col < boundary
                        && range.right_col >= boundary
                });
            if inside_merge { continue; }
            let (column_index, edge) = if boundary == 0 {
                (0, CellEdgeFlags::LEFT)
            } else if boundary == table.columns.len() {
                (boundary - 1, CellEdgeFlags::RIGHT)
            } else {
                (boundary - 1, CellEdgeFlags::RIGHT)
            };
            let row = &table.rows[row_index];
            let cell = row.cells.get(column_index);
            let style_chain = [
                cell.and_then(|cell| cell.style.as_ref()),
                row.style.as_ref(),
                table.columns.get(column_index).and_then(|column| column.style.as_ref()),
                table.base_style.as_ref(),
            ];
            result.extend(table_border_lines(
                point(x[boundary], y[row_index]),
                point(x[boundary], y[row_index + 1]),
                normal,
                &table.common,
                &style_chain,
                edge,
            ));
        }
    }
    for boundary in 0..y.len() {
        for column_index in 0..table.columns.len() {
            let inside_merge = boundary > 0
                && boundary < table.rows.len()
                && merged.iter().any(|range| {
                    column_index >= range.left_col
                        && column_index <= range.right_col
                        && range.top_row < boundary
                        && range.bottom_row >= boundary
                });
            if inside_merge { continue; }
            let (row_index, edge) = if flows_up {
                if boundary == 0 {
                    (0, CellEdgeFlags::BOTTOM)
                } else {
                    (boundary - 1, CellEdgeFlags::TOP)
                }
            } else if boundary == 0 {
                (0, CellEdgeFlags::TOP)
            } else {
                (boundary - 1, CellEdgeFlags::BOTTOM)
            };
            let row = &table.rows[row_index];
            let cell = row.cells.get(column_index);
            let style_chain = [
                cell.and_then(|cell| cell.style.as_ref()),
                row.style.as_ref(),
                table.columns.get(column_index).and_then(|column| column.style.as_ref()),
                table.base_style.as_ref(),
            ];
            result.extend(table_border_lines(
                point(x[column_index], y[boundary]),
                point(x[column_index + 1], y[boundary]),
                normal,
                &table.common,
                &style_chain,
                edge,
            ));
        }
    }

    for (row_index, row) in table.rows.iter().enumerate() {
        for (column_index, cell) in row.cells.iter().enumerate().take(table.columns.len()) {
            let range = merged.iter().find(|range| range.contains(row_index, column_index));
            if range.is_some_and(|range| {
                range.top_row != row_index || range.left_col != column_index
            }) {
                continue;
            }
            let row_end = range
                .map(|range| range.bottom_row.min(table.rows.len() - 1))
                .unwrap_or(row_index);
            let column_end = range
                .map(|range| range.right_col.min(table.columns.len() - 1))
                .unwrap_or(column_index);
            let value = cell
                .contents
                .iter()
                .filter(|content| {
                    matches!(
                        content.content_type,
                        TableCellContentType::Value | TableCellContentType::Field
                    )
                })
                .map(|content| content.value.display())
                .filter(|value| !value.is_empty())
                .collect::<Vec<_>>()
                .join(r"\P");
            if value.is_empty() {
                continue;
            }
            let content = cell.contents.iter().find(|content| {
                matches!(
                    content.content_type,
                    TableCellContentType::Value | TableCellContentType::Field
                )
            });
            // Style precedence is cell -> row -> column -> table base style,
            // evaluated independently for each property override.
            let style_chain = [
                cell.style.as_ref(),
                row.style.as_ref(),
                table.columns.get(column_index).and_then(|column| column.style.as_ref()),
                table.base_style.as_ref(),
            ];
            let style_for = |property| {
                style_chain
                    .iter()
                    .flatten()
                    .copied()
                    .find(|style| style.sets(property))
            };
            let height = content
                .filter(|content| content.sets(CellStylePropertyFlags::TEXT_HEIGHT))
                .map(|content| content.text_height)
                .filter(|height| height.is_finite() && *height > 0.0)
                .or_else(|| style_for(CellStylePropertyFlags::TEXT_HEIGHT)
                    .map(|style| style.text_height)
                    .filter(|height| height.is_finite() && *height > 0.0))
                .or_else(|| content.map(|content| content.text_height)
                    .filter(|height| height.is_finite() && *height > 0.0))
                .unwrap_or(2.5);
            let margin_left = style_for(CellStylePropertyFlags::MARGIN_LEFT)
                .map(|style| style.margin_left).unwrap_or(0.0);
            let margin_right = style_for(CellStylePropertyFlags::MARGIN_RIGHT)
                .map(|style| style.margin_right).unwrap_or(0.0);
            let margin_top = style_for(CellStylePropertyFlags::MARGIN_TOP)
                .map(|style| style.margin_top).unwrap_or(0.0);
            let margin_bottom = style_for(CellStylePropertyFlags::MARGIN_BOTTOM)
                .map(|style| style.margin_bottom).unwrap_or(0.0);
            let left = x[column_index] + margin_left;
            let right = x[column_end + 1] - margin_right;
            let (top, bottom) = if flows_up {
                (y[row_end + 1] - margin_top, y[row_index] + margin_bottom)
            } else {
                (y[row_index] + margin_top, y[row_end + 1] - margin_bottom)
            };
            let alignment = content
                .filter(|content| content.sets(CellStylePropertyFlags::ALIGNMENT))
                .map(|content| content.alignment)
                .or_else(|| style_for(CellStylePropertyFlags::ALIGNMENT).map(|style| style.alignment))
                .filter(|alignment| (1..=9).contains(alignment))
                .unwrap_or(5);
            let anchor_x = match alignment {
                1 | 4 | 7 => left,
                3 | 6 | 9 => right,
                _ => (left + right) * 0.5,
            };
            let anchor_y = match alignment {
                1 | 2 | 3 => top,
                7 | 8 | 9 => bottom,
                _ => (bottom + top) * 0.5,
            };
            let mut text = MText::with_value(
                value,
                point(anchor_x, anchor_y),
            )
            .with_height(height)
            .with_width((right - left).max(0.0));
            text.common = inherit_common(&table.common);
            text.normal = normal;
            text.rotation = content
                .filter(|content| content.rotation.is_finite() && content.rotation.abs() > 1e-12)
                .map(|content| content.rotation)
                .or_else(|| style_for(CellStylePropertyFlags::ROTATION).map(|style| style.rotation))
                .filter(|rotation| rotation.is_finite())
                .unwrap_or(cell.rotation);
            if let Some(color) = content
                .filter(|content| content.sets(CellStylePropertyFlags::CONTENT_COLOR))
                .map(|content| content.color)
                .or_else(|| style_for(CellStylePropertyFlags::CONTENT_COLOR).map(|style| style.content_color))
            {
                text.common.color = color;
            }
            if let Some(style_name) = content
                .map(|content| content.text_style_name.as_str())
                .filter(|name| !name.is_empty())
                .or_else(|| style_for(CellStylePropertyFlags::TEXT_STYLE)
                    .map(|style| style.text_style_name.as_str())
                    .filter(|name| !name.is_empty()))
            {
                text.style = style_name.to_string();
            }
            text.attachment_point = AttachmentPoint::from(alignment as i16);
            result.push(EntityType::MText(Box::new(text)));
        }
    }
    result
}

fn explode_hatch(hatch: &Hatch) -> Vec<EntityType> {
    // Decompose hatch boundary paths into line/arc entities.
    let common = &hatch.common;
    let elevation = hatch.elevation;
    let normal = hatch.normal;
    let mut result = Vec::new();

    for path in &hatch.paths {
        for edge in &path.edges {
            match edge {
                BoundaryEdge::Line(le) => {
                    result.push(line_entity(
                        Vector3::new(le.start.x, le.start.y, elevation),
                        Vector3::new(le.end.x, le.end.y, elevation),
                        0.0,
                        normal,
                        common,
                    ));
                }
                BoundaryEdge::CircularArc(arc_edge) => {
                    let (sa, ea) = if arc_edge.counter_clockwise {
                        (arc_edge.start_angle, arc_edge.end_angle)
                    } else {
                        (-arc_edge.end_angle, -arc_edge.start_angle)
                    };
                    result.push(EntityType::Arc(Arc {
                        common: inherit_common(common),
                        center: Vector3::new(arc_edge.center.x, arc_edge.center.y, elevation),
                        radius: arc_edge.radius,
                        start_angle: normalize_angle(sa),
                        end_angle: normalize_angle(ea),
                        thickness: 0.0,
                        normal,
                    }));
                }
                BoundaryEdge::EllipticArc(ea_edge) => {
                    let (start_parameter, end_parameter) = if ea_edge.counter_clockwise {
                        (ea_edge.start_angle, ea_edge.end_angle)
                    } else {
                        // Clockwise HATCH edges store mirrored parameters.
                        // Reverse the geometric endpoints for CCW ELLIPSE.
                        (-ea_edge.end_angle, -ea_edge.start_angle)
                    };
                    result.push(EntityType::Ellipse(Ellipse {
                        common: inherit_common(common),
                        center: Vector3::new(ea_edge.center.x, ea_edge.center.y, elevation),
                        major_axis: Vector3::new(
                            ea_edge.major_axis_endpoint.x,
                            ea_edge.major_axis_endpoint.y,
                            0.0,
                        ),
                        minor_axis_ratio: ea_edge.minor_axis_ratio,
                        start_parameter,
                        end_parameter,
                        normal,
                    }));
                }
                BoundaryEdge::Spline(sp_edge) => {
                    let control_points: Vec<Vector3> = sp_edge
                        .control_points
                        .iter()
                        .map(|cp| Vector3::new(cp.x, cp.y, elevation))
                        .collect();
                    if control_points.len() >= 2 {
                        let mut spline =
                            Spline::from_control_points(sp_edge.degree, control_points);
                        spline.common = inherit_common(common);
                        spline.flags.rational = sp_edge.rational;
                        spline.flags.periodic = sp_edge.periodic;
                        spline.knots = sp_edge.knots.clone();
                        result.push(EntityType::Spline(spline));
                    }
                }
                BoundaryEdge::Polyline(pl_edge) => {
                    // Each vertex has (x, y, bulge) stored in Vector3.
                    let verts = &pl_edge.vertices;
                    let n = verts.len();
                    let seg_count = if pl_edge.is_closed {
                        n
                    } else {
                        n.saturating_sub(1)
                    };
                    for i in 0..seg_count {
                        let v1 = &verts[i];
                        let v2 = &verts[(i + 1) % n];
                        let bulge = v1.z; // bulge stored in z component
                        if bulge.abs() < 1e-10 {
                            result.push(line_entity(
                                Vector3::new(v1.x, v1.y, elevation),
                                Vector3::new(v2.x, v2.y, elevation),
                                0.0,
                                normal,
                                common,
                            ));
                        } else {
                            result.push(arc_from_bulge(
                                v1.x, v1.y, v2.x, v2.y, bulge, elevation, 0.0, normal, common,
                            ));
                        }
                    }
                }
            }
        }
    }

    result
}

impl EntityType {
    /// Explode this entity using ACAD's standalone-object rules.
    ///
    /// Primitive curves and faces that ACAD refuses to explode return an
    /// empty vector. Legacy exporters can use flatten instead.
    pub fn explode(&self) -> Vec<EntityType> {
        match self {
            EntityType::Helix(helix) => {
                let mut spline = helix.spline.clone();
                spline.common = inherit_common(&helix.common);
                vec![EntityType::Spline(spline)]
            }
            EntityType::MText(e) => explode_mtext(e),
            EntityType::LwPolyline(e) => explode_lwpolyline(e),
            EntityType::Polyline2D(e) => explode_polyline2d(e),
            EntityType::Polyline(e) => explode_polyline3d(e),
            EntityType::Polyline3D(e) => explode_polyline3d_new(e),
            EntityType::Dimension(e) => explode_dimension(e),
            EntityType::Leader(e) => explode_leader(e),
            EntityType::MultiLeader(e) => explode_multileader_native(e),
            EntityType::MLine(e) => explode_mline(e),
            EntityType::Table(e) => explode_table(e),
            EntityType::Wipeout(e) => explode_wipeout(e),
            EntityType::Hatch(e) => hatch::explode_hatch(e),
            EntityType::Mesh(e) => explode_mesh_native(e),
            EntityType::PolyfaceMesh(e) => explode_polyface_mesh_native(e),
            EntityType::PolygonMesh(e) => explode_polygon_mesh_native(e),
            EntityType::Region(e) => explode_region(e),
            EntityType::Solid3D(e) => explode_solid3d(e),
            EntityType::Body(e) => explode_body(e),
            EntityType::Surface(e) => explode_surface(e),
            EntityType::Circle(_)
            | EntityType::Arc(_)
            | EntityType::Ellipse(_)
            | EntityType::Spline(_)
            | EntityType::Solid(_)
            | EntityType::Face3D(_)
            | EntityType::Point(_)
            | EntityType::Line(_)
            | EntityType::Text(_)
            | EntityType::Ray(_)
            | EntityType::XLine(_)
            | EntityType::Viewport(_)
            | EntityType::Block(_)
            | EntityType::BlockEnd(_)
            | EntityType::Seqend(_)
            | EntityType::Insert(_)
            | EntityType::AttributeDefinition(_)
            | EntityType::AttributeEntity(_)
            | EntityType::RasterImage(_)
            | EntityType::Tolerance(_)
            | EntityType::Shape(_)
            | EntityType::Underlay(_)
            | EntityType::Ole2Frame(_)
            | EntityType::Light(_)
            | EntityType::SectionSymbol(_)
            | EntityType::ViewBorder(_)
            | EntityType::Extended(_)
            | EntityType::Unknown(_) => Vec::new(),
        }
    }

    /// Flatten this entity into the library's historical primitive geometry.
    /// This is retained for format conversion such as R12.
    pub fn flatten(&self) -> Vec<EntityType> {
        match self {
            // Complex entities that decompose.
            EntityType::Circle(e) => explode_circle(e),
            EntityType::Ellipse(e) => explode_ellipse(e),
            EntityType::LwPolyline(e) => explode_lwpolyline(e),
            EntityType::Polyline2D(e) => explode_polyline2d(e),
            EntityType::Polyline(e) => explode_polyline3d(e),
            EntityType::Polyline3D(e) => explode_polyline3d_new(e),
            EntityType::Solid(e) => explode_solid(e),
            EntityType::Face3D(e) => explode_face3d(e),
            EntityType::Spline(e) => explode_spline(e),
            EntityType::Helix(e) => explode_spline(&e.spline),
            EntityType::MText(e) => explode_mtext(e),
            EntityType::Dimension(e) => explode_dimension(e),
            EntityType::Leader(e) => flatten_leader(e),
            EntityType::MultiLeader(e) => explode_multileader(e),
            EntityType::MLine(e) => explode_mline(e),
            EntityType::Hatch(e) => explode_hatch(e),
            EntityType::Mesh(e) => explode_mesh(e),
            EntityType::PolyfaceMesh(e) => explode_polyface_mesh(e),
            EntityType::PolygonMesh(e) => explode_polygon_mesh(e),

            // Atomic / non-decomposable entities.
            EntityType::Point(_)
            | EntityType::Line(_)
            | EntityType::Arc(_)
            | EntityType::Text(_)
            | EntityType::Ray(_)
            | EntityType::XLine(_)
            | EntityType::Viewport(_)
            | EntityType::Block(_)
            | EntityType::BlockEnd(_)
            | EntityType::Seqend(_)
            | EntityType::Insert(_)
            | EntityType::AttributeDefinition(_)
            | EntityType::AttributeEntity(_)
            | EntityType::RasterImage(_)
            | EntityType::Solid3D(_)
            | EntityType::Region(_)
            | EntityType::Body(_)
            | EntityType::Surface(_)
            | EntityType::Table(_)
            | EntityType::Tolerance(_)
            | EntityType::Wipeout(_)
            | EntityType::Shape(_)
            | EntityType::Underlay(_)
            | EntityType::Ole2Frame(_)
            | EntityType::Light(_)
            | EntityType::SectionSymbol(_)
            | EntityType::ViewBorder(_)
            | EntityType::Extended(_)
            | EntityType::Unknown(_) => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod table_render_tests {
    use super::*;

    #[test]
    fn merged_table_cells_remove_internal_grid_edges_and_center_text_over_span() {
        let mut table = Table::new(Vector3::ZERO, 2, 2);
        table.set_column_width(0, 2.0);
        table.set_column_width(1, 2.0);
        table.set_uniform_row_height(1.0);
        table.set_cell_text(0, 0, "标题");
        table.merge_cells(CellRange::new(0, 0, 0, 1));

        let parts = explode_table(&table);
        let line_count = parts
            .iter()
            .filter(|part| matches!(part, EntityType::Line(_)))
            .count();
        assert_eq!(line_count, 11, "only the merged cell's internal vertical edge is removed");

        let title = parts.iter().find_map(|part| match part {
            EntityType::MText(text) => Some(text),
            _ => None,
        }).expect("merged title text");
        assert!((title.insertion_point.x - 2.0).abs() < 1e-9);
        assert!((title.insertion_point.y + 0.5).abs() < 1e-9);
    }

    #[test]
    fn bottom_up_table_uses_lower_left_insertion_point() {
        let mut table = Table::new(Vector3::ZERO, 2, 1);
        table.set_uniform_row_height(1.0);
        table.set_cell_text(0, 0, "bottom row");
        table.set_cell_text(1, 0, "top row");
        let style = TableStyle {
            flow_direction: TableFlowDirection::Up,
            ..TableStyle::new("BottomUp")
        };

        let parts = explode_table_with_style(&table, Some(&style));
        let mut ys = parts.iter().filter_map(|part| match part {
            EntityType::Line(line) => Some([line.start.y, line.end.y]),
            _ => None,
        }).flatten().collect::<Vec<_>>();
        ys.sort_by(f64::total_cmp);
        assert!((ys[0] - 0.0).abs() < 1e-9);
        assert!((ys[ys.len() - 1] - 2.0).abs() < 1e-9);

        let mut text_y = parts.iter().filter_map(|part| match part {
            EntityType::MText(text) => Some(text.insertion_point.y),
            _ => None,
        }).collect::<Vec<_>>();
        text_y.sort_by(f64::total_cmp);
        assert_eq!(text_y.len(), 2);
        assert!((text_y[0] - 0.5).abs() < 1e-9);
        assert!((text_y[1] - 1.5).abs() < 1e-9);
    }

    #[test]
    fn non_merged_first_row_keeps_its_internal_column_edge() {
        let mut table = Table::new(Vector3::ZERO, 2, 2);
        table.set_cell_text(0, 0, "普通表头");
        let parts = explode_table(&table);
        let line_count = parts
            .iter()
            .filter(|part| matches!(part, EntityType::Line(_)))
            .count();
        assert_eq!(line_count, 12, "non-empty text is not evidence of a merged row");
    }

    #[test]
    fn table_cell_border_overrides_color_and_line_weight() {
        let mut table = Table::new(Vector3::ZERO, 1, 1);
        let mut style = CellStyle::new();
        style.applied_border_edges = CellEdgeFlags::ALL;
        style.top_border.override_flags |= BorderPropertyFlags::COLOR
            | BorderPropertyFlags::LINE_WEIGHT;
        style.top_border.color = crate::types::Color::from_rgb(12, 34, 56);
        style.top_border.line_weight = crate::types::LineWeight::Value(50);
        table.rows[0].cells[0].style = Some(style);

        let top_y = 0.0;
        let parts = explode_table(&table);
        let top = parts.iter().find_map(|part| match part {
            EntityType::Line(line)
                if (line.start.y - top_y).abs() < 1e-9
                    && (line.end.y - top_y).abs() < 1e-9 => Some(line),
            _ => None,
        }).expect("top border should be emitted");
        assert_eq!(top.common.color, crate::types::Color::from_rgb(12, 34, 56));
        assert_eq!(top.common.line_weight, crate::types::LineWeight::Value(50));
    }

    #[test]
    fn invisible_table_cell_border_is_not_emitted() {
        let mut table = Table::new(Vector3::ZERO, 1, 1);
        let mut style = CellStyle::new();
        style.applied_border_edges = CellEdgeFlags::ALL;
        style.top_border.override_flags |= BorderPropertyFlags::INVISIBILITY;
        style.top_border.invisible = true;
        table.rows[0].cells[0].style = Some(style);

        let top_y = 0.0;
        let parts = explode_table(&table);
        let top_count = parts.iter().filter(|part| match part {
            EntityType::Line(line) => {
                (line.start.y - top_y).abs() < 1e-9 && (line.end.y - top_y).abs() < 1e-9
            }
            _ => false,
        }).count();
        assert_eq!(top_count, 0);
    }

    #[test]
    fn cell_background_override_emits_a_solid_hatch() {
        let mut table = Table::new(Vector3::ZERO, 1, 1);
        let mut style = CellStyle::new();
        style.fill_enabled = true;
        style.property_flags |= CellStylePropertyFlags::BACKGROUND_COLOR;
        style.background_color = crate::types::Color::from_rgb(255, 0, 0);
        table.rows[0].cells[0].style = Some(style);

        let parts = explode_table(&table);
        let backgrounds = parts.iter().filter_map(|part| match part {
            EntityType::Hatch(hatch) => Some(hatch),
            _ => None,
        }).collect::<Vec<_>>();
        assert_eq!(backgrounds.len(), 1);
        assert!(backgrounds[0].is_solid);
        assert_eq!(backgrounds[0].common.color, crate::types::Color::from_rgb(255, 0, 0));
        assert_eq!(backgrounds[0].paths.len(), 1);
    }

    #[test]
    fn table_cell_style_controls_text_alignment_height_and_margins() {
        let mut table = Table::new(Vector3::ZERO, 1, 1);
        table.set_uniform_row_height(1.0);
        table.set_cell_text(0, 0, "Cell");
        let mut style = CellStyle::new();
        style.property_flags |= CellStylePropertyFlags::ALIGNMENT
            | CellStylePropertyFlags::TEXT_HEIGHT
            | CellStylePropertyFlags::MARGIN_LEFT
            | CellStylePropertyFlags::MARGIN_TOP
            | CellStylePropertyFlags::MARGIN_RIGHT
            | CellStylePropertyFlags::MARGIN_BOTTOM;
        style.alignment = 1;
        style.text_height = 0.5;
        style.margin_left = 0.1;
        style.margin_top = 0.2;
        style.margin_right = 0.3;
        style.margin_bottom = 0.1;
        table.rows[0].cells[0].style = Some(style);

        let parts = explode_table(&table);
        let text = parts.iter().find_map(|part| match part {
            EntityType::MText(text) => Some(text),
            _ => None,
        }).expect("table cell text");
        assert_eq!(text.attachment_point, AttachmentPoint::TopLeft);
        assert!((text.insertion_point.x - 0.1).abs() < 1e-9);
        assert!((text.insertion_point.y + 0.2).abs() < 1e-9);
        assert!((text.height - 0.5).abs() < 1e-9);
        assert!((text.rectangle_width - 2.1).abs() < 1e-9);
    }
}
