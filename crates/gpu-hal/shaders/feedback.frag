#version 450

#ifdef FROM_COPY
layout(set = 0, binding = 0) uniform sampler2D previous;
#else
layout(input_attachment_index = 0, set = 0, binding = 0) uniform subpassInput previous;
#endif
layout(location = 0) out vec4 color;

void main() {
#ifdef FROM_COPY
    vec4 value = texelFetch(previous, ivec2(gl_FragCoord.xy), 0);
#else
    vec4 value = subpassLoad(previous);
#endif
    color = vec4(value.g, value.r, 1.0 - value.b, value.a);
}
