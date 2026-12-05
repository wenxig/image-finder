use image::{Rgb, RgbImage};
use std::{fs, process::Command};

#[test]
fn verifies_cross_format_pairs_and_rejects_images_with_only_a_matching_top_band() {
    let tmp = tempfile::tempdir().unwrap();
    let images = tmp.path().join("查重 测试");
    fs::create_dir(&images).unwrap();
    let mut image = RgbImage::from_fn(256, 256, |x, y| Rgb([x as u8, y as u8, 150]));
    for ext in ["png", "jpg", "webp"] {
        image.save(images.join(format!("原图.{ext}"))).unwrap();
    }
    for (x, y, p) in image.enumerate_pixels_mut() {
        if y >= 64 {
            *p = Rgb([0, x as u8, 0]);
        }
    }
    image.save(images.join("仅顶部相同.png")).unwrap();
    fs::write(images.join("损坏.jpg"), [255, 216, 255, 1]).unwrap();
    let scan = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_image-finder"))
            .env("IMAGE_FINDER_CACHE_DIR", tmp.path().join("缓存"))
            .arg(&images)
            .arg("96")
            .args(args)
            .output()
            .unwrap()
    };
    let fast = scan(&["--fast"]);
    let exact = scan(&[]);
    assert_eq!(fast.status.code(), Some(2));
    assert_eq!(exact.status.code(), Some(2));
    assert_eq!(fast.stdout, exact.stdout);
    assert_eq!(String::from_utf8(fast.stdout).unwrap().lines().count(), 3);
}
