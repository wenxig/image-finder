#import <Foundation/Foundation.h>
#import <ImageIO/ImageIO.h>

// Writes side × side RGBA pixels with EXIF orientation applied.
bool apple_webp_thumbnail(const char *path, size_t side, uint8_t *rgba, double *aspect) {
    @autoreleasepool {
        NSURL *url = [NSURL fileURLWithFileSystemRepresentation:path isDirectory:NO relativeToURL:nil];
        CGImageSourceRef src = CGImageSourceCreateWithURL((__bridge CFURLRef)url, NULL);
        if (!src) return false;
        NSDictionary *props = CFBridgingRelease(CGImageSourceCopyPropertiesAtIndex(src, 0, NULL));
        double w = [props[(__bridge NSString *)kCGImagePropertyPixelWidth] doubleValue];
        double h = [props[(__bridge NSString *)kCGImagePropertyPixelHeight] doubleValue];
        int orientation = [props[(__bridge NSString *)kCGImagePropertyOrientation] intValue];
        if (w < 1 || h < 1 || w * h > 128 * 1024 * 1024) {
            CFRelease(src);
            return false;
        }
        *aspect = orientation >= 5 && orientation <= 8 ? h / w : w / h;
        NSDictionary *options = @{
            (__bridge NSString *)kCGImageSourceCreateThumbnailFromImageAlways: @YES,
            (__bridge NSString *)kCGImageSourceCreateThumbnailWithTransform: @YES,
            (__bridge NSString *)kCGImageSourceThumbnailMaxPixelSize: @(4 * side)
        };
        CGImageRef image = CGImageSourceCreateThumbnailAtIndex(src, 0, (__bridge CFDictionaryRef)options);
        CFRelease(src);
        if (!image) return false;
        CGColorSpaceRef space = CGColorSpaceCreateDeviceRGB();
        CGContextRef ctx = CGBitmapContextCreate(rgba, side, side, 8, side * 4, space,
            kCGImageAlphaPremultipliedLast | kCGBitmapByteOrder32Big);
        CGColorSpaceRelease(space);
        if (ctx) {
            CGRect rect = CGRectMake(0, 0, side, side);
            CGContextSetRGBFillColor(ctx, 1, 1, 1, 1);
            CGContextFillRect(ctx, rect);
            CGContextSetInterpolationQuality(ctx, kCGInterpolationHigh);
            CGContextDrawImage(ctx, rect, image);
            CGContextRelease(ctx);
        }
        CGImageRelease(image);
        return ctx != NULL;
    }
}
