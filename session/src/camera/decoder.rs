// What the desktop sends of its camera, decoded: H.264, as its browser makes it, into pictures as the
// camera shows them (picture.rs). By the decoder of FFmpeg (libavcodec), the one that has the encoders
// of video.rs, asked for each picture as soon as it has it
use std::ptr::null_mut;

use ffmpeg_sys_next as ff;
use remote_protocol::{CAMERA_HEIGHT, CAMERA_WIDTH};

use super::Decode;
use super::picture::{BYTES, Planes, yuyv};

pub struct H264 {
    context: *mut ff::AVCodecContext,
    packet: *mut ff::AVPacket,
    frame: *mut ff::AVFrame,
    picture: Vec<u8>, // the last one made
    awaits_key: bool, // nothing is decoded until a picture that needs none before it
}

// SAFETY: what FFmpeg has of it is only used by whoever has it, one thread at a time
unsafe impl Send for H264 {}

impl Drop for H264 {
    fn drop(&mut self) {
        // SAFETY: each is null or what this decoder allocated, used nowhere else
        unsafe {
            ff::avcodec_free_context(&mut self.context);
            ff::av_packet_free(&mut self.packet);
            ff::av_frame_free(&mut self.frame);
        }
    }
}

impl H264 {
    pub fn new() -> Result<H264, String> {
        // SAFETY: plain calls into FFmpeg, each result checked; what is allocated is freed when dropped
        unsafe {
            let codec = ff::avcodec_find_decoder(ff::AVCodecID::AV_CODEC_ID_H264);
            if codec.is_null() {
                return Err("this FFmpeg has no decoder of H.264".to_owned());
            }
            let decoder = H264 { context: ff::avcodec_alloc_context3(codec), packet: ff::av_packet_alloc(), frame: ff::av_frame_alloc(), picture: vec![0; BYTES], awaits_key: true };
            if decoder.context.is_null() || decoder.packet.is_null() || decoder.frame.is_null() {
                return Err("FFmpeg has no memory for a decoder".to_owned());
            }
            (*decoder.context).flags |= ff::AV_CODEC_FLAG_LOW_DELAY as i32;
            (*decoder.context).thread_count = 1; // more would hold pictures back to decode several at once
            // No picture bigger than the camera's is any use: none is made, whatever the video says
            (*decoder.context).max_pixels = CAMERA_WIDTH as i64 * CAMERA_HEIGHT as i64;
            match ff::avcodec_open2(decoder.context, codec, null_mut()) {
                0.. => Ok(decoder),
                code => Err(format!("the decoder of H.264 does not start ({code})")),
            }
        }
    }
}

impl Decode for H264 {
    fn decode(&mut self, key: bool, data: &[u8]) -> Option<&[u8]> {
        if self.awaits_key && !key {
            return None;
        }
        // SAFETY: the packet gets room for the data, which is copied into it; the frame that comes out
        // is read within the size of each of its planes, and let go before the next
        unsafe {
            if ff::av_new_packet(self.packet, data.len() as i32) < 0 {
                return None;
            }
            std::ptr::copy_nonoverlapping(data.as_ptr(), (*self.packet).data, data.len());
            let taken = ff::avcodec_send_packet(self.context, self.packet);
            ff::av_packet_unref(self.packet);
            if taken < 0 {
                self.forget(); // broken: what follows it needs it
                return None;
            }
            self.awaits_key = false;
            // Every picture that came out of it, the last one the one shown: one left in the decoder
            // would have it take no more
            let mut made = false;
            while ff::avcodec_receive_frame(self.context, self.frame) >= 0 {
                made |= self.take_frame();
            }
            made.then_some(&self.picture[..])
        }
    }

    fn forget(&mut self) {
        // SAFETY: the context of this decoder, which is open
        unsafe { ff::avcodec_flush_buffers(self.context) };
        self.awaits_key = true;
    }
}

impl H264 {
    // The picture the decoder just made, as the camera shows it, if it is of the camera's size and of
    // a kind it knows. False: it is not
    //
    // SAFETY: `self.frame` is a picture the decoder made, which is let go here
    unsafe fn take_frame(&mut self) -> bool {
        // SAFETY: each plane is read within its rows, of the length the decoder says
        unsafe {
            let frame = &*self.frame;
            let formats = [ff::AVPixelFormat::AV_PIX_FMT_YUV420P as i32, ff::AVPixelFormat::AV_PIX_FMT_YUVJ420P as i32];
            let strides = [frame.linesize[0], frame.linesize[1], frame.linesize[2]];
            let fits = [frame.width as u32, frame.height as u32] == [CAMERA_WIDTH, CAMERA_HEIGHT] && formats.contains(&frame.format) && strides.iter().all(|stride| *stride > 0);
            if fits {
                let (width, height) = (CAMERA_WIDTH as usize, CAMERA_HEIGHT as usize);
                let strides = strides.map(|stride| stride as usize);
                let plane = |index: usize, rows: usize| std::slice::from_raw_parts(frame.data[index], strides[index] * rows);
                let full_range = frame.color_range == ff::AVColorRange::AVCOL_RANGE_JPEG || frame.format == formats[1];
                let planes = Planes { size: [width, height], light: plane(0, height), blue: plane(1, height / 2), red: plane(2, height / 2), strides, full_range };
                yuyv(&planes, &mut self.picture);
            }
            ff::av_frame_unref(self.frame);
            fits
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video;
    use remote_protocol::Rect;

    const SIZE: [u32; 2] = [CAMERA_WIDTH, CAMERA_HEIGHT];

    // A picture of the camera's size: white on the left, black on the right
    fn half_white() -> Vec<u8> {
        let row: Vec<u8> = (0..CAMERA_WIDTH).flat_map(|x| if x < CAMERA_WIDTH / 2 { [255, 255, 255, 255] } else { [0, 0, 0, 255] }).collect();
        row.repeat(CAMERA_HEIGHT as usize)
    }

    // The light of a pixel of a picture as the camera shows it, and its two colors
    fn at(picture: &[u8], x: usize, y: usize) -> (u8, u8, u8) {
        let two = (y * CAMERA_WIDTH as usize + x / 2 * 2) * 2;
        (picture[two + (x % 2) * 2], picture[two + 1], picture[two + 3])
    }

    fn near(level: u8, to: u8) -> bool {
        level.abs_diff(to) <= 3
    }

    #[test]
    fn what_the_desktop_sends_is_shown_as_the_camera_shows_it() {
        // What a browser sends is H.264 like the one the processor makes for a window
        let maker = video::open(&video::Choice::Cpu, None).unwrap().expect("an encoder");
        let mut encoder = maker.video.encoder(SIZE).unwrap();
        let first = encoder.encode(&half_white(), Rect::whole(SIZE)).unwrap();
        let next = encoder.encode(&half_white(), Rect::whole(SIZE)).unwrap();
        assert!(first.key && !next.key);

        let mut decoder = H264::new().unwrap();
        // One that needs the ones before it shows nothing while there was none
        assert!(decoder.decode(false, &next.data).is_none());
        for (key, data) in [(true, &first.data), (false, &next.data)] {
            let shown = decoder.decode(key, data).expect("each picture is shown as it arrives");
            assert_eq!(shown.len(), BYTES);
            let (light, blue, red) = at(shown, 100, 100);
            assert!(near(light, 235) && near(blue, 128) && near(red, 128), "{light} {blue} {red}");
            let (light, blue, red) = at(shown, 1101, 600);
            assert!(near(light, 16) && near(blue, 128) && near(red, 128), "{light} {blue} {red}");
        }
    }

    #[test]
    fn what_does_not_decode_shows_nothing_until_a_picture_that_needs_none_before_it() {
        let maker = video::open(&video::Choice::Cpu, None).unwrap().expect("an encoder");
        let mut encoder = maker.video.encoder(SIZE).unwrap();
        let first = encoder.encode(&half_white(), Rect::whole(SIZE)).unwrap();
        let next = encoder.encode(&half_white(), Rect::whole(SIZE)).unwrap();
        let mut decoder = H264::new().unwrap();
        assert!(decoder.decode(true, &first.data).is_some());
        // Told to forget what came before, as when the desktop's camera starts again
        decoder.forget();
        assert!(decoder.decode(false, &next.data).is_none());
        assert!(decoder.decode(true, &first.data).is_some());
        // A picture of another size is not one of the camera's
        let mut other = maker.video.encoder([640, 480]).unwrap();
        let small = other.encode(&vec![255; 640 * 480 * 4], Rect::whole([640, 480])).unwrap();
        assert!(decoder.decode(true, &small.data).is_none());
    }
}
