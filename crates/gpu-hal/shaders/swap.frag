#version 450

layout(set = 0, binding = 0) uniform sampler2D generated;
layout(location = 0) out vec4 color;

void main() {
    color = texelFetch(generated, ivec2(gl_FragCoord.xy), 0).grba;
}
