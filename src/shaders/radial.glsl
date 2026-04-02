// Radial audio visualizer shader — bars + curve modes
// GLSL ES 3.10 — single file with VERTEX/FRAGMENT guards
// #version directive is prepended by the Rust compile_shader() function.

precision highp float;

layout(std140, binding = 0) uniform Uniforms {
    float size;
    float center_radius;
    float bar_width;
    float line_width;
    vec4 color;
    float depth_divisor;
    uint num_bars_per_side;
    uint mode;
    uint num_curve_points;
    float offset_x;
    float offset_y;
    float rotation;
    float _pad;
};

#ifdef VERTEX

out vec2 v_uv;

void main() {
    vec2 pos[3] = vec2[3](
        vec2(-1.0, -1.0),
        vec2( 3.0, -1.0),
        vec2(-1.0,  3.0)
    );
    gl_Position = vec4(pos[gl_VertexID], 0.0, 1.0);
    v_uv = (pos[gl_VertexID] * 0.5 + 0.5) * size;
    v_uv.y = size - v_uv.y;
}

#endif

#ifdef FRAGMENT

layout(std430, binding = 1) readonly buffer BarHeights {
    float bar_heights[];
};

layout(std430, binding = 2) readonly buffer CurvePoints {
    vec2 curve_points[];
};

in vec2 v_uv;
layout(location = 0) out vec4 frag_color;

const float PI = 3.14159265358979323846;
const float TWO_PI = 6.28318530717958647692;

vec4 shade_bar(float dist, float pixel_angle, float center_angle, float magnitude) {
    float bar_h = magnitude * 200.0;
    if (bar_h < 0.5) {
        return vec4(0.0);
    }

    float inner_r = center_radius;
    float outer_r = inner_r + bar_h;

    if (dist < inner_r - 0.5 || dist > outer_r + 0.5) {
        return vec4(0.0);
    }

    // Branchless angular wrapping
    float delta = pixel_angle - center_angle;
    delta -= round(delta / TWO_PI) * TWO_PI;

    float angular_px = abs(delta) * dist;
    float half_w = bar_width * 0.5;
    float half_w_aa = half_w + 0.5;

    if (angular_px > half_w_aa) {
        return vec4(0.0);
    }

    // Anti-aliasing
    float edge_aa = clamp(half_w_aa - angular_px, 0.0, 1.0);
    float inner_aa = clamp(dist - inner_r + 0.5, 0.0, 1.0);
    float outer_aa = clamp(outer_r + 0.5 - dist, 0.0, 1.0);

    float aa = edge_aa * inner_aa * outer_aa;
    if (aa < 0.01) {
        return vec4(0.0);
    }

    float depth = (dist - inner_r) / depth_divisor + 1.0;
    vec3 col = min(color.rgb * depth, vec3(1.0));
    float a = color.a * aa;

    return vec4(col * a, a);
}

vec4 render_bars(vec2 px, float half_size) {
    vec2 d = px - half_size;
    float dist = length(d);

    if (dist < center_radius - 0.5) {
        return vec4(0.0);
    }

    uint n = num_bars_per_side;
    float step_angle = PI / float(n);
    float raw_angle = atan(d.y, d.x);

    // Right side: angle range [-PI/2, +PI/2]
    {
        float off = raw_angle + PI * 0.5;
        if (off >= 0.0 && off <= PI) {
            uint bar_idx = uint(floor(off / step_angle));
            if (bar_idx < n) {
                float ca = -PI * 0.5 + (float(bar_idx) + 0.5) * step_angle;
                return shade_bar(dist, raw_angle, ca, bar_heights[bar_idx]);
            }
        }
    }

    // Left side: angles go from -PI/2 counterclockwise
    {
        float off = -(raw_angle + PI * 0.5);
        if (off < 0.0) {
            off += TWO_PI;
        }
        if (off >= 0.0 && off <= PI) {
            uint bar_idx = uint(floor(off / step_angle));
            if (bar_idx < n) {
                float ca = -PI * 0.5 - (float(bar_idx) + 0.5) * step_angle;
                return shade_bar(dist, raw_angle, ca, bar_heights[n + bar_idx]);
            }
        }
    }

    return vec4(0.0);
}

vec4 render_curve(vec2 px, float half_size) {
    float half_w = line_width * 0.5;
    uint n = num_curve_points;

    if (n < 2u) {
        return vec4(0.0);
    }

    float expand = half_w + 0.5;
    float threshold_sq = expand * expand;
    float min_dist_sq = 1e20;
    vec2 best_closest = vec2(0.0);

    // Cache previous point to avoid redundant storage reads.
    vec2 prev = curve_points[0];

    for (uint i = 0u; i < n; i++) {
        vec2 a = prev;
        uint next_idx = (i == n - 1u) ? 0u : i + 1u;
        vec2 b = curve_points[next_idx];
        prev = b;

        // AABB early-out per segment
        if (any(lessThan(px, min(a, b) - expand)) || any(greaterThan(px, max(a, b) + expand))) {
            continue;
        }

        vec2 seg_d = b - a;
        float seg_len_sq = dot(seg_d, seg_d);
        if (seg_len_sq < 0.001) {
            continue;
        }

        float t = clamp(dot(px - a, seg_d) / seg_len_sq, 0.0, 1.0);
        vec2 closest = a + t * seg_d;
        vec2 diff = px - closest;
        float d_sq = dot(diff, diff);

        if (d_sq < min_dist_sq) {
            min_dist_sq = d_sq;
            best_closest = closest;
        }
    }

    if (min_dist_sq > threshold_sq) {
        return vec4(0.0);
    }

    // Single sqrt only for fragments that actually hit the line.
    float min_dist = sqrt(min_dist_sq);

    float aa = (min_dist > half_w - 0.5) ? clamp(expand - min_dist, 0.0, 1.0) : 1.0;
    if (aa < 0.01) {
        return vec4(0.0);
    }

    vec2 dc = best_closest - vec2(half_size);
    float from_center = sqrt(dot(dc, dc)) - center_radius;
    float depth = max(from_center, 0.0) / depth_divisor + 1.0;

    vec3 col = min(color.rgb * depth, vec3(1.0));
    float a = color.a * aa;

    return vec4(col * a, a);
}

void main() {
    float half_size = size * 0.5;
    vec2 center_pos = vec2(half_size + offset_x, half_size + offset_y);
    vec2 rel = v_uv - center_pos;
    float cos_r = cos(rotation);
    float sin_r = sin(rotation);
    vec2 rotated = vec2(
        rel.x * cos_r + rel.y * sin_r,
       -rel.x * sin_r + rel.y * cos_r
    );
    vec2 px = rotated + half_size;

    if (mode == 0u) {
        frag_color = render_bars(px, half_size);
    } else {
        frag_color = render_curve(px, half_size);
    }
}

#endif
