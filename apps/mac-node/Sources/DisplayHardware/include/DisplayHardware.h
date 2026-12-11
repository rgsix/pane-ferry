#import <Foundation/Foundation.h>
#import <CoreGraphics/CoreGraphics.h>

NS_ASSUME_NONNULL_BEGIN
/// Owns one WindowServer display. Releasing the last reference unplugs it.
@interface PFExtensionDisplay : NSObject
@property(class, nonatomic, readonly) BOOL available;
@property(nonatomic, readonly) CGDirectDisplayID displayID;
@property(nonatomic, readonly) double configuredRefreshRate;
- (nullable instancetype)initWithWidth:(unsigned int)width height:(unsigned int)height
                           refreshRate:(double)refreshRate;
- (instancetype)init NS_UNAVAILABLE;
@end
NS_ASSUME_NONNULL_END
