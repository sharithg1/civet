//! Small copies of images, to draw in messages: GPUI keeps every image it
//! decodes at its full size, which for screenshots is tens of megabytes
//! each.

use std::sync::Arc;

use gpui::{RenderImage, Size, px, size};

/// The largest an image is drawn, in points.
const MAX_WIDTH: f32 = 360.;
const MAX_HEIGHT: f32 = 260.;
/// Pixels to a point on the displays Civet runs on.
const DENSITY: f32 = 2.;

/// An image ready to draw.
#[derive(Debug, Clone)]
pub struct Picture {
    pub image: Arc<RenderImage>,
    /// How large, in points.
    pub size: Size<gpui::Pixels>,
}

/// The size an image of `width` x `height` pixels is drawn at.
fn fit(width: u32, height: u32) -> (f32, f32) {
    let (w, h) = (width.max(1) as f32, height.max(1) as f32);
    let scale = (MAX_WIDTH / w).min(MAX_HEIGHT / h).min(1.);
    ((w * scale).max(1.), (h * scale).max(1.))
}

/// Decodes an image and makes it small. Slow: not on the UI's thread. None
/// when it is no image, or of a kind that isn't drawn.
pub fn picture(data: &[u8]) -> Option<Picture> {
    let full = image::load_from_memory(data).ok()?;
    let (w, h) = fit(full.width(), full.height());
    let (pw, ph) = ((w * DENSITY).ceil() as u32, (h * DENSITY).ceil() as u32);
    let small = if full.width() > pw || full.height() > ph {
        full.thumbnail(pw, ph)
    } else {
        full
    };
    let mut pixels = small.into_rgba8();
    // GPUI draws BGRA.
    for p in pixels.pixels_mut() {
        p.0.swap(0, 2);
    }
    Some(Picture {
        image: Arc::new(RenderImage::new(vec![image::Frame::new(pixels)])),
        size: size(px(w), px(h)),
    })
}

/// A PNG of one colour.
#[cfg(test)]
pub(crate) fn png(width: u32, height: u32) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(width, height, image::Rgba([200, 30, 10, 255]))
        .write_to(&mut out, image::ImageFormat::Png)
        .unwrap();
    out.into_inner()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_images_get_small_and_keep_their_shape() {
        let p = picture(&png(3600, 1800)).unwrap();
        assert_eq!(p.size, size(px(360.), px(180.)));
        assert_eq!(p.image.size(0).width.0, 720);
        assert_eq!(p.image.as_bytes(0).unwrap()[..4], [10, 30, 200, 255]);
        let p = picture(&png(40, 20)).unwrap();
        assert_eq!(p.size, size(px(40.), px(20.)));
        assert_eq!(p.image.size(0).width.0, 40);
        assert!(picture(b"no image").is_none());
    }
}
