// Un solo pase: stretch/rotación -> tone-map HDR -> color -> LUT -> NV12 (BT.709 limitado).
cbuffer Params : register(b0) {
    float2 dstSize;      // lienzo en píxeles
    float2 contentMin;   // rectángulo de imagen dentro del lienzo, en píxeles
    float2 contentSize;
    uint rotation;       // DXGI_MODE_ROTATION
    uint flags;          // 1 = HDR scRGB, 2 = LUT activa, 4 = puntero
    float vibrance;
    float saturation;
    float invGamma;
    float contrast;
    float brightness;
    float hdrScale;      // 80 / nits del blanco SDR
    float lutSize;
    float pad0;
    float3 lutMin; float pad1;
    float3 lutMax; float pad2;
    float2 srcSize;      // escritorio capturado en píxeles, ya orientado
    float2 cursorPos;    // esquina del puntero en ese escritorio
    float2 cursorSize; float2 pad3;
};
// PLAIN: variante sin ningún ajuste de color (lo habitual), que se ahorra toda esa aritmética.

Texture2D<float4> Source : register(t0);
Texture3D<float4> Lut : register(t1);
// El puntero pintado sobre negro (capa 0) y sobre blanco (capa 1).
Texture2DArray<float4> Cursor : register(t2);
SamplerState LinearClamp : register(s0);
RWTexture2D<float> LumaOut : register(u0);
RWTexture2D<float2> ChromaOut : register(u1);

static const float3 LUMA = float3(0.2126, 0.7152, 0.0722);

float3 linearToSrgb(float3 c) {
    return c <= 0.0031308 ? c * 12.92 : 1.055 * pow(abs(c), 1.0 / 2.4) - 0.055;
}

float3 shade(float2 pixel) {
    float2 uv = (pixel - contentMin) / contentSize;
    if (any(uv < 0.0) || any(uv >= 1.0)) return 0.0;
    // La superficie de DDA llega sin rotar.
    float2 suv = uv;
    if (rotation == 2)      suv = float2(uv.y, 1.0 - uv.x);
    else if (rotation == 3) suv = 1.0 - uv;
    else if (rotation == 4) suv = float2(1.0 - uv.y, uv.x);

    float3 c = Source.SampleLevel(LinearClamp, suv, 0).rgb;
    if (flags & 4) {
        float2 p = uv * srcSize - cursorPos;
        if (all(p >= 0.0) && all(p < cursorSize)) {
            // Con las dos capas salen igual la transparencia y los punteros que invierten el fondo.
            float3 black = Cursor.SampleLevel(LinearClamp, float3(p / cursorSize, 0), 0).rgb;
            float3 white = Cursor.SampleLevel(LinearClamp, float3(p / cursorSize, 1), 0).rgb;
            c = saturate(black + c * (white - black));
        }
    }
#ifdef PLAIN
    return c;
#else
    if (flags & 1) {
        c = max(c * hdrScale, 0.0);
        // Identidad hasta 0.8; por encima comprime las luces hacia 1.
        c = c <= 0.8 ? c : 0.8 + 0.2 * (1.0 - exp(-(c - 0.8) / 0.2));
        c = linearToSrgb(c);
    }
    c = saturate((c - 0.5) * contrast + 0.5 + brightness);
    c = pow(c, invGamma);
    float luma = dot(c, LUMA);
    // Vibrance: refuerza más los tonos poco saturados.
    float sat = max(c.r, max(c.g, c.b)) - min(c.r, min(c.g, c.b));
    c = saturate(lerp(luma.xxx, c, 1.0 + vibrance * (1.0 - sat)));
    c = saturate(lerp(dot(c, LUMA).xxx, c, saturation));
    if (flags & 2) {
        float3 t = saturate((c - lutMin) / (lutMax - lutMin));
        c = saturate(Lut.SampleLevel(LinearClamp, t * ((lutSize - 1.0) / lutSize) + 0.5 / lutSize, 0).rgb);
    }
    return c;
#endif
}

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint2 base = id.xy * 2;
    if (any(base >= uint2(dstSize))) return;
    float3 sum = 0.0;
    for (uint i = 0; i < 4; ++i) {
        uint2 p = base + uint2(i & 1, i >> 1);
        float3 c = shade(float2(p) + 0.5);
        sum += c;
        LumaOut[p] = (16.0 + 219.0 * dot(c, LUMA)) / 255.0;
    }
    float3 avg = sum * 0.25;
    float y = dot(avg, LUMA);
    float2 cbcr = float2((avg.b - y) / 1.8556, (avg.r - y) / 1.5748);
    ChromaOut[id.xy] = (128.0 + 224.0 * cbcr) / 255.0;
}
