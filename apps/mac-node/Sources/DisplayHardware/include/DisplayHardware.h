#import <Foundation/Foundation.h>
#import <CoreGraphics/CoreGraphics.h>

NS_ASSUME_NONNULL_BEGIN
/// Owns one WindowServer display. Releasing the last reference unplugs it.
@interface PFExtensionDisplay : NSObject
@property(class, nonatomic, readonly) BOOL available;
@property(nonatomic, readonly) CGDirectDisplayID displayID;
@property(nonatomic, readonly) unsigned int pixelWidth, pixelHeight;
@property(nonatomic, readonly) unsigned int logicalWidth, logicalHeight;
@property(nonatomic, readonly) BOOL hiDPI;
@property(nonatomic, readonly) double configuredRefreshRate;
/// Call after WindowServer publishes the display, before reporting its mode.
- (BOOL)activateMode;
- (nullable instancetype)initWithWidth:(unsigned int)width height:(unsigned int)height
                           refreshRate:(double)refreshRate;
- (nullable instancetype)initWithWidth:(unsigned int)width height:(unsigned int)height
                           refreshRate:(double)refreshRate hiDPI:(BOOL)hiDPI;
- (nullable instancetype)initWithWidth:(unsigned int)width height:(unsigned int)height
                           refreshRate:(double)refreshRate hiDPI:(BOOL)hiDPI
                                  name:(NSString *)name productID:(unsigned int)productID
                             serialNum:(unsigned int)serialNum;
- (instancetype)init NS_UNAVAILABLE;
@end
NS_ASSUME_NONNULL_END
