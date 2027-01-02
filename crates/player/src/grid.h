// The table control: a view-based NSTableView with no cell views. Each NSTableRowView draws its row's cells with Core
// Text, so a row costs one small view however many columns it has (docs/table.md, "The view"). AppKit keeps what it is
// good at: the header, column moves and resizing, whole-row selection, the keyboard, scrolling and accessibility.
//
// It holds no row data: only the shown order, as row indexes. Text, columns and every change go through a vf_source.
#import <Cocoa/Cocoa.h>

// Where the rows come from (tableview.rs `Source`). Main thread; strings returned are given back with `free`.
typedef struct {
  int (*rows)(uint32_t *out, int cap, uint64_t *generation);
  int (*cell)(uint64_t generation, uint32_t row, int field, char *out, int cap);
  char *(*act)(const char *json);
  void (*visible)(int first, int last);
  void (*free)(char *p);
} vf_source;

// VF_FIELD_NOTE + a field: more about its cell, for the tooltip and VoiceOver.
enum { VF_FIELD_ID = -2, VF_FIELD_NOTE = 1000 };

@class VFGrid;
@protocol VFGridOwner <NSObject>
- (void)grid:(VFGrid *)g open:(NSString *)videoId;                    // double-click or Return
- (void)grid:(VFGrid *)g send:(NSString *)command;                    // from a row's menu (app.rs `menu_command`)
- (void)grid:(VFGrid *)g clicked:(NSInteger)field add:(BOOL)add;      // a header; add: with Shift or Command
- (void)grid:(VFGrid *)g fillMenu:(NSMenu *)m forColumn:(NSInteger)field;  // a header's menu (field -1: beside the columns)
- (void)gridColumnsChanged:(VFGrid *)g;                               // moved or resized by hand
- (void)gridScrolled:(VFGrid *)g;
@end

@interface VFGrid : NSObject
@property(readonly) NSScrollView *scroll;
@property(readonly) NSTableView *table;
@property(weak) id<VFGridOwner> owner;
@property(readonly) NSInteger count;  // shown rows
- (instancetype)initWithSource:(const vf_source *)source;
// Do something (tableview.rs `act`) and give the answer.
- (NSDictionary *)act:(NSDictionary *)what;
// Read the order again, and the columns, sort and selection from `state`. The selection and the scroll
// position stay with their rows; a new list starts at its top, unless only rows were taken out (`shrunk`).
- (void)sync:(NSDictionary *)state;
- (void)redraw;
// Redraw these cells (a bit per field) of the row with this index, when it is on screen.
- (void)redrawRow:(uint32_t)row fields:(uint64_t)fields generation:(uint64_t)generation;
// The columns as they stand: [{"field": n, "width": w}].
- (NSArray<NSDictionary *> *)columns;
// How far the end of the list is below the view, in points.
- (CGFloat)below;
@end
