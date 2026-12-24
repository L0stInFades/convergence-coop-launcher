// Everything on screen that is not text: the title art, light, mist, motes,
// the progress burning along the emblem's lower arc, and the frosted panel.
//
// "Stage" coordinates are the title art's own pixels, 1920 wide, so light can
// be laid exactly over what is painted there. "Dips" are interface units.

cbuffer Frame : register(b0)
{
    float2 g_size;      // back buffer, pixels
    float  g_scale;     // pixels per dip
    float  g_time;
    float4 g_cell_a;    // atlas rectangle of the current title frame
    float4 g_cell_b;    // and of the one after it
    float4 g_band;      // selection glow, dips: centre, half extent
    float4 g_panel;     // message panel, dips: centre, half extent
    float2 g_sway;      // pointer parallax, -1..1
    float  g_blend;     // from cell a to cell b
    float  g_art;       // 1 when the title art is loaded
    float  g_reveal;    // fade in from black
    float  g_surge;     // launch energy
    float  g_progress;  // lit part of the lower arc
    float  g_track;     // visibility of the lit arc
    float  g_fault;     // 0 grace, 1 ember
    float  g_flash;
    float  g_band_on;
    float  g_panel_on;
    float  g_flow;      // mote clock; runs faster while surging
    float  g_nodes;     // visibility of the stage markers
    float2 g_unused;
};

Texture2D    t_first  : register(t0);
Texture2D    t_second : register(t1);
Texture2D    t_third  : register(t2);
SamplerState s_linear : register(s0);

static const float2 ART    = float2(1920, 1080);
static const float2 CENTRE = float2(960, 540);
static const float  ZOOM   = 0.985;             // hides the edges while swaying
static const float  AXIS   = 956;               // the emblem's light column
static const float2 ARC    = float2(624, 664);  // lower arc: left end, width
static const float3 GOLD   = float3(1.00, 0.62, 0.25);
static const float3 CYAN   = float3(0.20, 0.70, 0.88);
static const float3 EMBER  = float3(1.00, 0.17, 0.05);

float2 to_stage(float2 pixel)
{
    return (pixel / g_scale * 1.5 - CENTRE) * ZOOM + CENTRE + g_sway * float2(8, 4.5);
}

float2 to_pixel(float2 stage, float depth)
{
    return ((stage - g_sway * float2(8, 4.5) * depth - CENTRE) / ZOOM + CENTRE) / 1.5 * g_scale;
}

float hash(float2 p)
{
    p = frac(p * float2(123.34, 456.21));
    p += dot(p, p + 45.32);
    return frac(p.x * p.y);
}

float noise(float2 p)
{
    float2 i = floor(p), f = frac(p);
    f = f * f * (3 - 2 * f);
    return lerp(lerp(hash(i), hash(i + float2(1, 0)), f.x),
                lerp(hash(i + float2(0, 1)), hash(i + 1), f.x), f.y);
}

float fbm(float2 p)
{
    float sum = 0, gain = 0.5;
    for (int i = 0; i < 4; i++)
    {
        sum += noise(p) * gain;
        p = float2(p.x * 1.6 + p.y * 1.2, p.y * 1.6 - p.x * 1.2) + 7.1;
        gain *= 0.5;
    }
    return sum;
}

// The painted lower arc, fitted to the title art (0.6 px rms).
float arc_y(float x)
{
    float u = (x - AXIS) / 330, uu = u * u;
    return 658.04 - 124.133 * uu - 23.01 * uu * uu;
}

float arc_slope(float x)
{
    float u = (x - AXIS) / 330;
    return -(248.266 * u + 92.04 * u * u * u) / 330;
}

float4 vs_full(uint id : SV_VertexID) : SV_Position
{
    return float4((id & 1) * 4.0 - 1, (id >> 1) * -4.0 + 1, 0, 1);
}

// ---- scene ------------------------------------------------------------------

float3 title(float2 p)
{
    float2 uv = clamp(p, 0.75, ART - 0.75) / ART;
    float3 a = t_first.SampleLevel(s_linear, g_cell_a.xy + uv * g_cell_a.zw, 0).rgb;
    float3 b = t_first.SampleLevel(s_linear, g_cell_b.xy + uv * g_cell_b.zw, 0).rgb;
    return pow(max(lerp(a, b, g_blend), 0), 2.2) * (1 - smoothstep(1030, 1080, p.y));
}

float stroke(float distance, float width)
{
    return exp(-distance * distance / (width * width)) + 0.22 * exp(-abs(distance) / (width * 7));
}

// Stands in for the title art when it cannot be read.
float3 painted_sky(float2 p)
{
    float2 q = p / 1080;
    float3 c = lerp(float3(0.0045, 0.0085, 0.022), float3(0.012, 0.023, 0.050), saturate(q.y * 1.2));
    float lean = q.x - 0.96 - (0.35 - q.y) * 0.45;
    float river = exp(-lean * lean * 7);
    c += river * pow(fbm(q * 3.1 + 2), 2) * float3(0.10, 0.065, 0.23);
    c += river * pow(fbm(q * 6.3 + 9), 4) * float3(0.30, 0.42, 1.10);
    for (int i = 0; i < 2; i++)
    {
        float2 grid = p / (i ? 8.0 : 19.0), id = floor(grid);
        float seed = hash(id + i * 17);
        float2 offset = frac(grid) - 0.5 - (float2(hash(id + 3), hash(id + 5)) - 0.5) * 0.6;
        float star = step(0.90, seed) * exp(-dot(offset, offset) * 70);
        c += star * (0.12 + river * 0.6) * (0.6 + 0.4 * sin(g_time * (1 + seed * 2) + seed * 90))
           * lerp(float3(0.5, 0.8, 1), float3(1, 0.9, 0.75), frac(seed * 37));
    }

    float2 e = p - float2(AXIS, 0);
    float3 ink = lerp(GOLD, CYAN, smoothstep(210, 520, p.y));
    float rough = 0.55 + 0.75 * noise(p * 0.07);
    float glow = stroke(length(e - float2(0, 292)) - 114, 2.2)
               + stroke(length(e - float2(0, 372)) - 150, 1.8) * 0.6
               + stroke((p.y - arc_y(p.x)) / sqrt(1 + pow(arc_slope(p.x), 2)), 2.4)
                 * step(abs(e.x), 332) * (1 - smoothstep(240, 332, abs(e.x)))
               + stroke(length(e - float2(0, -243)) - 305, 2.2) * step(p.y, 80) * (1 - smoothstep(90, 160, abs(e.x)))
               + stroke(e.x, 2.0) * smoothstep(50, 70, p.y) * (1 - smoothstep(690, 760, p.y));
    c += ink * glow * rough * 0.55;

    float ridge = 800 - 60 * fbm(float2(p.x * 0.004, 1)) - 130 * smoothstep(0.45, 1, abs(p.x - 960) / 960);
    c *= 1 - 0.985 * smoothstep(-3, 3, p.y - ridge);
    return c;
}

float3 beam(float2 p)
{
    float dx = p.x - AXIS;
    float span = smoothstep(30, 120, p.y) * (1 - smoothstep(650, 780, p.y));
    float flow = noise(float2(dx * 0.05, p.y * 0.012 + g_flow * 1.2))
               * noise(float2(dx * 0.11 + 7, p.y * 0.031 + g_flow * 2.0));
    float3 ink = lerp(GOLD, CYAN, smoothstep(240, 520, p.y));
    return ink * span * (exp(-dx * dx / 12) * (0.2 + 1.7 * flow)
                       + exp(-abs(dx) / (15 + 30 * g_surge)) * (0.05 + 0.30 * flow));
}

float3 mist(float2 p)
{
    float low = fbm(float2(p.x * 0.0021 + g_time * 0.011, p.y * 0.0060 - g_time * 0.004));
    float high = fbm(float2(p.x * 0.0047 - g_time * 0.016, p.y * 0.0100 + 3));
    float zone = smoothstep(650, 880, p.y) * (1 - 0.75 * smoothstep(960, 1152, p.y));
    float side = smoothstep(0.25, 0.95, abs(p.x - 960) / 960);
    return lerp(float3(0.0075, 0.0125, 0.0230), float3(0.0160, 0.0105, 0.0045), side) * low * high * zone * 1.5;
}

float3 trail(float2 p)
{
    float along = (p.x - ARC.x) / ARC.y;
    float slope = arc_slope(p.x);
    float d = (p.y - arc_y(p.x)) / sqrt(1 + slope * slope);
    float3 ink = lerp(lerp(CYAN, GOLD, smoothstep(0.15, 0.95, along)), EMBER, g_fault);

    float ends = smoothstep(0, 0.05, along) * (1 - smoothstep(0.95, 1, along));
    float lit = ends * (1 - smoothstep(-0.004, 0.004, along - g_progress));
    float shimmer = 0.7 + 0.6 * noise(float2(p.x * 0.03 - g_flow * 2.2, 3));
    float3 c = ink * lit * shimmer * (exp(-d * d / 3.0) * 2.4 + exp(-abs(d) / 8) * 0.30);

    float head_x = ARC.x + ARC.y * g_progress;
    float r = length(p - float2(head_x, arc_y(head_x)));
    float moving = smoothstep(0, 0.02, g_progress) * (1 - smoothstep(0.97, 1, g_progress));
    c += ink * moving * (exp(-r * r / 22) * 5 + exp(-r / 15) * 0.7);

    for (int i = 0; i < 6; i++)
    {
        float at = (i + 0.5) / 6;
        float x = ARC.x + ARC.y * at;
        float2 q = abs(p - float2(x, arc_y(x)));
        float on = smoothstep(at - 0.012, at + 0.004, g_progress);
        // A four-pointed glint: bright along both axes, dark between them.
        float glint = exp(-min(q.x, q.y) * 1.1 - max(q.x, q.y) / (3.5 + 5.5 * on));
        c += lerp(float3(0.30, 0.42, 0.50), ink * 3.2, on) * glint * g_nodes;
    }
    return c * g_track;
}

float4 ps_scene(float4 pos : SV_Position) : SV_Target
{
    float2 p = to_stage(pos.xy);
    float3 c;
    [branch] if (g_art > 0.5) c = title(p); else c = painted_sky(p);

    // The emblem's own bright strokes answer the launch.
    float breath = 0.5 + 0.5 * sin(g_time * 0.8);
    float near = 1 - smoothstep(110, 480, length((p - float2(AXIS, 330)) * float2(0.8, 1)));
    float bright = smoothstep(0.06, 0.45, dot(c, float3(0.25, 0.5, 0.25)));
    c += c * bright * near * (0.10 * breath + 1.3 * g_surge);

    c += beam(p) * (0.10 + 0.05 * breath + 0.85 * g_surge) * (1 - 0.8 * g_fault);
    c += mist(p);
    c += trail(p);
    return float4(c, 1);
}

// ---- motes ------------------------------------------------------------------

struct Mote
{
    float4 pos  : SV_Position;
    float2 at   : TEXCOORD0;
    float3 tint : COLOR0;
};

Mote vs_mote(uint corner : SV_VertexID, uint id : SV_InstanceID)
{
    float4 r = float4(hash(float2(id, 1.7)), hash(float2(id, 5.3)), hash(float2(id, 9.1)), hash(float2(id, 13.9)));
    float4 k = float4(hash(float2(id, 21.3)), hash(float2(id, 27.7)), hash(float2(id, 33.1)), hash(float2(id, 39.7)));
    float age = frac(g_flow * lerp(0.05, 0.12, r.y) + r.z);
    float2 p;
    float3 tint;
    float size;
    if (r.x < 0.5)
    {
        // Embers rise off the autumn trees.
        p = float2(r.w * 1920, 1020 - age * lerp(240, 640, k.x));
        p.x += sin(g_flow * lerp(0.25, 0.7, k.y) + k.z * 6.283) * 24 + age * 70 * (k.w - 0.3);
        size = lerp(0.7, 2.0, k.y * k.y);
        tint = lerp(GOLD, EMBER, 0.25 + 0.75 * g_fault) * lerp(0.35, 2.0, k.z * k.z);
    }
    else
    {
        // Starlight converges on the emblem.
        float turn = k.x * 6.283 + age * lerp(0.7, 2.0, k.y);
        p = float2(AXIS, 340) + float2(cos(turn), sin(turn) * 0.7) * lerp(460, 24, pow(age, 1.5));
        size = lerp(0.8, 1.9, k.w);
        tint = lerp(lerp(CYAN, float3(0.45, 0.30, 1.0), k.z), EMBER, g_fault)
             * lerp(0.3, 1.5, k.y) * (0.6 + 1.6 * g_surge);
    }
    float fade = sin(age * 3.14159);
    fade *= 0.75 + 0.25 * sin(g_time * lerp(2, 6, k.w) + r.w * 40);

    Mote o;
    o.at = float2(corner & 1, corner >> 1) * 2 - 1;
    o.tint = tint * fade;
    float2 pixel = to_pixel(p, 1 + k.w * 1.5) + o.at * size * 2.6 * g_scale;
    o.pos = float4(pixel / g_size * float2(2, -2) + float2(-1, 1), 0, 1);
    return o;
}

float4 ps_mote(Mote m) : SV_Target
{
    return float4(m.tint * max(exp(-dot(m.at, m.at) * 4.5) - 0.011, 0), 0);
}

// ---- blur chain -------------------------------------------------------------

float4 ps_down(float4 pos : SV_Position) : SV_Target
{
    float2 size;
    t_first.GetDimensions(size.x, size.y);
    float2 uv = pos.xy * 2 / size, o = 1 / size;
    float3 c = t_first.SampleLevel(s_linear, uv, 0).rgb * 4;
    c += t_first.SampleLevel(s_linear, uv + o * float2(-1, -1), 0).rgb;
    c += t_first.SampleLevel(s_linear, uv + o * float2(1, -1), 0).rgb;
    c += t_first.SampleLevel(s_linear, uv + o * float2(-1, 1), 0).rgb;
    c += t_first.SampleLevel(s_linear, uv + o, 0).rgb;
    return float4(c / 8, 1);
}

// t_first is the wider level, already blurred; t_second is this level's own.
float4 ps_up(float4 pos : SV_Position) : SV_Target
{
    float2 wide, own;
    t_first.GetDimensions(wide.x, wide.y);
    t_second.GetDimensions(own.x, own.y);
    float2 uv = pos.xy / own, o = 1 / wide;
    float3 c = 0;
    [unroll] for (int y = -1; y <= 1; y++)
        [unroll] for (int x = -1; x <= 1; x++)
            c += t_first.SampleLevel(s_linear, uv + o * float2(x, y), 0).rgb * (2 - abs(x)) * (2 - abs(y));
    return float4(lerp(t_second.Load(int3(pos.xy, 0)).rgb, c / 16, 0.72), 1);
}

// ---- final ------------------------------------------------------------------

float4 ps_final(float4 pos : SV_Position) : SV_Target
{
    float2 uv = pos.xy / g_size, d = pos.xy / g_scale;
    float3 c = t_first.SampleLevel(s_linear, uv, 0).rgb;
    float3 soft = t_second.SampleLevel(s_linear, uv, 0).rgb;
    c += soft * (0.10 + 0.22 * g_surge);

    // Panel: a dark band whose sides dissolve, like the game's own messages.
    // Behind it only the widest blur is left, so no lettering shows through.
    float2 q = abs(d - g_panel.xy) / g_panel.zw;
    float inside = (1 - smoothstep(0.52, 1, q.x)) * (1 - smoothstep(1 - 2 / g_panel.w, 1, q.y));
    c *= 1 - 0.62 * g_panel_on;
    float3 glass = t_third.SampleLevel(s_linear, uv, 0).rgb * 0.10 + float3(0.0022, 0.0030, 0.0050);
    c = lerp(c, glass, inside * g_panel_on * 0.985);

    // Selection: smoky light with a bright seam above and below.
    float2 b = (d - g_band.xy) / g_band.zw;
    float across = saturate(1 - abs(b.x));
    across = across * across * (3 - 2 * across);
    float smoke = fbm(float2(d.x * 0.010 - g_time * 0.07, (d.y - g_band.y) * 0.09 + 5));
    float3 warm = lerp(float3(0.36, 0.205, 0.066), float3(0.36, 0.080, 0.030), g_fault);
    float seam = exp(-pow((abs(d.y - g_band.y) - g_band.w) * 1.6, 2));
    c += warm * across * exp(-b.y * b.y * 1.8) * (0.08 + 1.05 * smoke * smoke) * g_band_on;
    c += warm * across * across * seam * 0.55 * g_band_on;

    // Arrival: a wave of light runs outward from the emblem.
    float burst = length(d - float2(AXIS, 480) / 1.5);
    float front = (burst - (1 - g_flash) * 980) / (45 + 190 * (1 - g_flash));
    float wave = exp(-front * front) * g_flash;
    c += c * wave * 2.4 + lerp(GOLD, 1, 0.3) * (wave * 0.10 + g_flash * g_flash * 1.5 * exp(-burst / 110));

    c *= g_reveal;
    c = c < 0.8 ? c : 1 - 0.2 * exp((0.8 - c) / 0.2);
    c = pow(max(c, 0), 1 / 2.2);
    // Dark gradients band badly in 8 bits without this.
    c += (hash(pos.xy + frac(g_time) * 61) + hash(pos.xy + 31.7 + frac(g_time) * 47) - 1) / 255;
    return float4(c, 1);
}
