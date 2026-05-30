// What the session has written by hand of PipeWire's headers (session/src/gnome/pipewire.rs, pod.rs and picture.rs),
// compared with the headers: this does not compile if any of it is another. What it writes, once run, is what those
// headers make of the object of a test of pod.rs, which has it in pipewire_pod.txt.
// scripts/check_gnome.sh does both
#include <stddef.h>
#include <stdio.h>
#include <pipewire/pipewire.h>
#include <spa/buffer/buffer.h>
#include <spa/buffer/meta.h>
#include <spa/node/command.h>
#include <spa/param/buffers.h>
#include <spa/param/format.h>
#include <spa/param/param.h>
#include <spa/param/video/format.h>
#include <spa/pod/builder.h>
#include <spa/support/loop.h>
#include <spa/utils/type.h>

#define IS(what, value) _Static_assert((what) == (value), #what)
#define AT(type, field, value) IS(offsetof(type, field), value)

// The buffers, and what is in them
AT(struct pw_buffer, buffer, 0);
AT(struct pw_buffer, user_data, 8);
IS(sizeof(struct spa_buffer), 24);
AT(struct spa_buffer, n_metas, 0);
AT(struct spa_buffer, n_datas, 4);
AT(struct spa_buffer, metas, 8);
AT(struct spa_buffer, datas, 16);
IS(sizeof(struct spa_meta), 16);
AT(struct spa_meta, type, 0);
AT(struct spa_meta, size, 4);
AT(struct spa_meta, data, 8);
IS(sizeof(struct spa_data), 40);
AT(struct spa_data, type, 0);
AT(struct spa_data, flags, 4);
AT(struct spa_data, fd, 8);
AT(struct spa_data, mapoffset, 16);
AT(struct spa_data, maxsize, 20);
AT(struct spa_data, data, 24);
AT(struct spa_data, chunk, 32);
IS(sizeof(struct spa_chunk), 16);
AT(struct spa_chunk, offset, 0);
AT(struct spa_chunk, size, 4);
AT(struct spa_chunk, stride, 8);
AT(struct spa_chunk, flags, 12);
IS(SPA_CHUNK_FLAG_CORRUPTED, 1);
IS(SPA_DATA_MemFd, 2);

// What comes with a frame
IS(SPA_META_Header, 1);
IS(sizeof(struct spa_meta_header), 32);
AT(struct spa_meta_header, seq, 24);
IS(sizeof(((struct spa_meta_header *)0)->seq), 8);
IS(SPA_META_VideoDamage, 3);
IS(sizeof(struct spa_meta_region), 16);
AT(struct spa_meta_region, region.position.x, 0);
AT(struct spa_meta_region, region.position.y, 4);
AT(struct spa_meta_region, region.size.width, 8);
AT(struct spa_meta_region, region.size.height, 12);
IS(SPA_META_Cursor, 5);
IS(sizeof(struct spa_meta_cursor), 28);
AT(struct spa_meta_cursor, id, 0);
AT(struct spa_meta_cursor, position, 8);
AT(struct spa_meta_cursor, hotspot.x, 16);
AT(struct spa_meta_cursor, hotspot.y, 20);
AT(struct spa_meta_cursor, bitmap_offset, 24);
IS(sizeof(struct spa_meta_bitmap), 20);
AT(struct spa_meta_bitmap, format, 0);
AT(struct spa_meta_bitmap, size.width, 4);
AT(struct spa_meta_bitmap, size.height, 8);
AT(struct spa_meta_bitmap, stride, 12);
AT(struct spa_meta_bitmap, offset, 16);

// The loop, which is turned by the methods it has
AT(struct pw_loop, control, 16);
AT(struct spa_loop_control, iface.cb.funcs, 16);
AT(struct spa_loop_control, iface.cb.data, 24);
AT(struct spa_loop_control_methods, get_fd, 8);
AT(struct spa_loop_control_methods, enter, 24);
AT(struct spa_loop_control_methods, leave, 32);
AT(struct spa_loop_control_methods, iterate, 40);

// The stream, and what it tells
IS(sizeof(struct spa_hook), 48);
AT(struct pw_stream_events, version, 0);
AT(struct pw_stream_events, state_changed, 16);
AT(struct pw_stream_events, param_changed, 40);
AT(struct pw_stream_events, add_buffer, 48);
AT(struct pw_stream_events, remove_buffer, 56);
AT(struct pw_stream_events, process, 64);
AT(struct pw_stream_events, command, 80);
_Static_assert(sizeof(struct pw_stream_events) <= 96, "it is told of more than there is room for");
_Static_assert(PW_VERSION_STREAM_EVENTS >= 2, "the version that has `command`");
IS(PW_STREAM_STATE_ERROR, -1);
IS(PW_STREAM_STATE_UNCONNECTED, 0);
IS(PW_STREAM_STATE_CONNECTING, 1);
IS(PW_STREAM_STATE_PAUSED, 2);
IS(PW_STREAM_STATE_STREAMING, 3);
IS(PW_DIRECTION_INPUT, 0);
IS(PW_STREAM_FLAG_AUTOCONNECT, 1 << 0);
IS(PW_STREAM_FLAG_MAP_BUFFERS, 1 << 2);
IS(PW_STREAM_FLAG_DRIVER, 1 << 3);
IS(PW_STREAM_FLAG_DONT_RECONNECT, 1 << 7);
IS(offsetof(struct spa_command, body.body.id), 12);
IS(SPA_NODE_COMMAND_RequestProcess, 10);

// The parameters
IS(SPA_TYPE_Id, 3);
IS(SPA_TYPE_Int, 4);
IS(SPA_TYPE_Rectangle, 10);
IS(SPA_TYPE_Fraction, 11);
IS(SPA_TYPE_Object, 15);
IS(SPA_TYPE_Choice, 19);
IS(SPA_CHOICE_None, 0);
IS(SPA_CHOICE_Range, 1);
IS(SPA_CHOICE_Flags, 4);
IS(SPA_TYPE_OBJECT_Format, 0x40003);
IS(SPA_TYPE_OBJECT_ParamBuffers, 0x40004);
IS(SPA_TYPE_OBJECT_ParamMeta, 0x40005);
IS(SPA_PARAM_EnumFormat, 3);
IS(SPA_PARAM_Format, 4);
IS(SPA_PARAM_Buffers, 5);
IS(SPA_PARAM_Meta, 6);
IS(SPA_FORMAT_mediaType, 1);
IS(SPA_FORMAT_mediaSubtype, 2);
IS(SPA_FORMAT_VIDEO_format, 0x20001);
IS(SPA_FORMAT_VIDEO_size, 0x20003);
IS(SPA_FORMAT_VIDEO_framerate, 0x20004);
IS(SPA_FORMAT_VIDEO_maxFramerate, 0x20005);
IS(SPA_PARAM_BUFFERS_buffers, 1);
IS(SPA_PARAM_BUFFERS_dataType, 6);
IS(SPA_PARAM_META_type, 1);
IS(SPA_PARAM_META_size, 2);
IS(SPA_MEDIA_TYPE_video, 2);
IS(SPA_MEDIA_SUBTYPE_raw, 1);
IS(SPA_VIDEO_FORMAT_BGRx, 8);
IS(SPA_VIDEO_FORMAT_RGBA, 11);

int main(void) {
    uint32_t words[256];
    struct spa_pod_builder builder = SPA_POD_BUILDER_INIT(words, sizeof(words));
    const struct spa_pod *pod = spa_pod_builder_add_object(&builder,
        SPA_TYPE_OBJECT_Format, SPA_PARAM_EnumFormat,
        1, SPA_POD_Id(8),
        2, SPA_POD_Int(-3),
        0x20003, SPA_POD_Rectangle(&SPA_RECTANGLE(1281, 801)),
        0x20004, SPA_POD_Fraction(&SPA_FRACTION(60, 1)),
        5, SPA_POD_CHOICE_RANGE_Int(4, 2, 8),
        6, SPA_POD_CHOICE_FLAGS_Int(6),
        0x20005, SPA_POD_CHOICE_RANGE_Fraction(&SPA_FRACTION(60, 1), &SPA_FRACTION(0, 1), &SPA_FRACTION(60, 1)));
    for (uint32_t at = 0; at < SPA_POD_SIZE(pod) / 4; at++) printf("%08x%c", words[at], at % 8 == 7 ? '\n' : ' ');
    if (SPA_POD_SIZE(pod) / 4 % 8) putchar('\n');
    return 0;
}
