// NV12 -> RGB pixel shader for the Windows renderer (adapted from
// tether-render d3d11/yuv.hlsl — same structure, BT.709 limited-range
// 8-bit: what the host's Video Processor and encoder produce).
//
// t0 = Y plane as R8_UNORM, t1 = interleaved UV as R8G8_UNORM (u = .x,
// v = .y). Output goes to a B8G8R8A8_UNORM render target.

cbuffer Params : register(b0)
{
    // .xy = aspect-preserving letterbox scale applied to NDC.
    float4 scale;
};

Texture2D<float> y_tex : register(t0);
Texture2D<float2> uv_tex : register(t1);
SamplerState samp : register(s0);

struct VsOut
{
    float4 pos : SV_Position;
    float2 uv : TEXCOORD0;
};

VsOut vs(uint vid : SV_VertexID)
{
    const float2 positions[6] =
    {
        float2(-1.0, -1.0), float2(1.0, -1.0), float2(1.0, 1.0),
        float2(-1.0, -1.0), float2(1.0, 1.0), float2(-1.0, 1.0)
    };
    const float2 uvs[6] =
    {
        float2(0.0, 1.0), float2(1.0, 1.0), float2(1.0, 0.0),
        float2(0.0, 1.0), float2(1.0, 0.0), float2(0.0, 0.0)
    };
    VsOut o;
    o.pos = float4(positions[vid] * scale.xy, 0.0, 1.0);
    o.uv = uvs[vid];
    return o;
}

float4 ps(VsOut i) : SV_Target
{
    float y = y_tex.Sample(samp, i.uv);
    float2 uv = uv_tex.Sample(samp, i.uv);
    // Limited-range BT.709 expansion.
    float yy = (y * 255.0 - 16.0) / 219.0;
    float u = (uv.x * 255.0 - 128.0) / 224.0;
    float v = (uv.y * 255.0 - 128.0) / 224.0;
    float3 rgb;
    rgb.r = yy + 1.5748 * v;
    rgb.g = yy - 0.187324 * u - 0.468124 * v;
    rgb.b = yy + 1.8556 * u;
    return float4(saturate(rgb), 1.0);
}
