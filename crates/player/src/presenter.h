// What presenter.m shares with library.m (the app's own window: the search field and the table).
#import <Cocoa/Cocoa.h>

enum { VF_EV_CLOSE = 1, VF_EV_TOGGLE = 2, VF_EV_SEEK_BY = 3, VF_EV_QUIT = 4, VF_EV_LAUNCHED = 5, VF_EV_REOPEN = 6, VF_EV_SEARCH = 7, VF_EV_FEED = 9, VF_EV_HISTORY = 10, VF_EV_WATCH_LATER = 11,
       VF_EV_VIDEO_CLOSE = 12, VF_EV_VIDEO_VIEW = 13, VF_EV_SHAPE = 14, VF_EV_MORE = 20 };

// Where the video window goes (place.rs `Placer`). Main thread.
typedef struct {
  NSRect (*frame)(double aspect, double area, double chrome, const NSRect *results, const NSRect *screens, int n);
  void (*moved)(NSRect frame, double chrome, int resized);
  void (*save)(void);
} vf_placer;

extern BOOL vf_signin_offered;  // sign-in is on: the menus have Sign In, History and Watch Later
extern NSString *vf_open_title;  // "Open in Chrome", or the browser of the settings
NSWindow *vf_app_window(void);
NSView *vf_app_content(void);
void vf_app_message_hide(void);  // the line in the middle of the window
void vf_send_event(int event, double value);
void vf_send_command(NSString *cmd);
// A menu item that sends `cmd` to the app (menu_command in app.rs).
NSMenuItem *vf_menu_item(NSString *title, NSString *cmd);
void vf_on_main(dispatch_block_t b);
void vf_on_main_sync(dispatch_block_t b);

void vf_window_show(const char *title);
void vf_video_front(void);

// bar.m: the bar over the bottom of the picture. Main thread.
NSView *vf_bar_make(NSRect frame, NSMenu *menu);
void vf_bar_end(void);
void vf_bar_volume(double level, BOOL muted);
void vf_bar_no_sound(BOOL none);
void vf_bar_shown(BOOL shown);  // presenter.m: what is at the bottom of the picture makes room for it
void vf_library_enable(void);  // library.m: build the window's content, once
void vf_library_focus_search(void);

// library.m: say this (nil: nothing any more) above the table. NO when no rows are listed, so it belongs in the middle
// of the window. Main thread.
BOOL vf_library_says(NSString *text);
