#version 450
layout(push_constant) uniform Push { vec4 color; float mixed; } push;
layout(location = 0) in vec3 shade;
layout(location = 0) out vec4 frag;
void main()
{
    frag = mix(push.color, vec4(shade, 1.0), push.mixed);
}
