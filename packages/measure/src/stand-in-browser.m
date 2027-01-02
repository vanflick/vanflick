// A browser for tests only (open-in-chrome.ts): it shows nothing and writes down how it was opened, one line each, into
// opened.txt beside its app: "start <arguments>" and "link <address>". Started again while it runs, the second one ends,
// as Chrome's does.
#import <Cocoa/Cocoa.h>

static void note(NSString *line) {
  NSString *at = [NSBundle.mainBundle.bundlePath.stringByDeletingLastPathComponent stringByAppendingPathComponent:@"opened.txt"];
  FILE *f = fopen(at.fileSystemRepresentation, "a");
  if (!f) return;
  fprintf(f, "%s\n", line.UTF8String);
  fclose(f);
}

@interface Opener : NSObject <NSApplicationDelegate>
@end
@implementation Opener
- (void)application:(NSApplication *)a openURLs:(NSArray<NSURL *> *)urls {
  for (NSURL *u in urls) note([@"link " stringByAppendingString:u.absoluteString]);
}
@end

int main(int argc, char **argv) {
  @autoreleasepool {
    NSMutableArray *args = [NSMutableArray new];
    for (int i = 1; i < argc; i++) [args addObject:@(argv[i])];
    note([@"start " stringByAppendingString:[args componentsJoinedByString:@" "]]);
    if ([NSRunningApplication runningApplicationsWithBundleIdentifier:NSBundle.mainBundle.bundleIdentifier].count > 1) return 0;
    static Opener *o;
    o = [Opener new];
    [NSApplication sharedApplication].delegate = o;
    [NSApp run];
  }
  return 0;
}
