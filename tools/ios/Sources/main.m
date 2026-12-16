#import <Foundation/Foundation.h>

extern void rustudio_ios_init_bridge(void);
extern int rustudio_ios_main(void);

int main(int argc, char *argv[]) {
    (void)argc;
    (void)argv;
    @autoreleasepool {
        rustudio_ios_init_bridge();
        // winit 0.30 invokes UIApplicationMain inside EventLoop::run_app.
        return rustudio_ios_main();
    }
}
