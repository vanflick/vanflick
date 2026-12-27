// Measures the player's sound against its picture from inside the player process, for avsync.ts only (tests; nothing of
// it is in the app). DYLD_INSERT_LIBRARIES loads it, so it needs no microphone, no recording permission and no change
// to the player. The clip has a white flash and a tone that start at the same moment every two seconds, and each says
// which marker it is (scripts/sync-clips.sh): the tone by its pitch, the flash by seven black or white blocks.
//
//   Sound: the audio unit's render callback is wrapped. The first loud sample after silence is an onset; its time is the
//     callback's own host time stamp (when Core Audio starts that buffer on the device) plus the sample's place in it.
//     The device's own delay comes after that and is added by avsync.ts. The buffer is then cleared: nothing is heard.
//   Picture: enqueueSampleBuffer: is wrapped. The first white frame after black is an onset; its time is the host time at
//     which the display layer's clock reaches the frame's time stamp (when it is enqueued late: that moment).
//
// Core Audio's answers can be replaced, so a delay or a second output needs no such device: the control file (AVSYNC_CTL)
// holds "<delay in ms, or - for the device's own> <0 or 1: the default output is an alias of the real one>". A change
// calls the listeners the player registered, as Core Audio would.
// Log (AVSYNC_LOG), one line each: "A <host ns> <marker> <delay ms>" and "V <host ns> <marker> <late: 0 or 1>";
// "F <host ns> <ms>": the first frame after a flush (a seek), and how long after it.
// # PROCESS-STORM-OK: one polling thread; nothing here starts a process.
#import <AVFoundation/AVFoundation.h>
#import <AudioToolbox/AudioToolbox.h>
#import <CoreAudio/CoreAudio.h>
#import <CoreVideo/CoreVideo.h>
#import <objc/runtime.h>
#include <dlfcn.h>
#include <mach/mach_time.h>
#include <pthread.h>
#include <stdatomic.h>

#define INTERPOSE(mine, theirs)                                                                         \
  __attribute__((used, section("__DATA,__interpose"))) static struct { const void *a, *b; } ip_##theirs = { \
      (const void *)(uintptr_t)&mine, (const void *)(uintptr_t)&theirs}

#define ALIAS 900001u  // the made-up id of the "second" output device

static _Atomic double delay_ms = -1;  // -1: the device's own answers
static atomic_int aliased;
static FILE *out;

static uint64_t host_ns(uint64_t t) {
  static mach_timebase_info_data_t tb;
  if (!tb.denom) mach_timebase_info(&tb);
  return t * tb.numer / tb.denom;
}

// ---- Core Audio's answers
static AudioDeviceID real_default(void) {
  AudioObjectPropertyAddress a = {kAudioHardwarePropertyDefaultOutputDevice, kAudioObjectPropertyScopeGlobal, 0};
  AudioDeviceID d = 0;
  UInt32 n = sizeof d;
  AudioObjectGetPropertyData(kAudioObjectSystemObject, &a, 0, NULL, &n, &d);  // not interposed inside this library
  return d;
}
static AudioObjectID real_of(AudioObjectID o) { return o == ALIAS ? real_default() : o; }
static double rate_of(AudioObjectID o) {
  AudioObjectPropertyAddress a = {kAudioDevicePropertyNominalSampleRate, kAudioObjectPropertyScopeGlobal, 0};
  double r = 0;
  UInt32 n = sizeof r;
  AudioObjectGetPropertyData(o, &a, 0, NULL, &n, &r);
  return r > 0 ? r : 48000;
}
static UInt32 u32_of(AudioObjectID o, AudioObjectPropertySelector s, AudioObjectPropertyScope scope) {
  AudioObjectPropertyAddress a = {s, scope, 0};
  UInt32 v = 0, n = sizeof v;
  return AudioObjectGetPropertyData(o, &a, 0, NULL, &n, &v) == noErr ? v : 0;
}
// The delay in force now: the one given, or the default device's own plus its first stream's.
static double delay_now(void) {
  double ms = atomic_load(&delay_ms);
  if (ms >= 0) return ms;
  AudioDeviceID d = real_default();
  UInt32 stream = u32_of(d, kAudioDevicePropertyStreams, kAudioObjectPropertyScopeOutput);
  UInt32 frames = u32_of(d, kAudioDevicePropertyLatency, kAudioObjectPropertyScopeOutput) +
                  (stream ? u32_of(stream, kAudioStreamPropertyLatency, kAudioObjectPropertyScopeGlobal) : 0);
  return frames * 1000.0 / rate_of(d);
}
static OSStatus my_get(AudioObjectID o, const AudioObjectPropertyAddress *a, UInt32 qn, const void *q, UInt32 *n, void *data) {
  double ms = atomic_load(&delay_ms);
  if (o == kAudioObjectSystemObject && a->mSelector == kAudioHardwarePropertyDefaultOutputDevice && atomic_load(&aliased)) {
    *(AudioDeviceID *)data = ALIAS;
    *n = sizeof(AudioDeviceID);
    return noErr;
  }
  if (o == kAudioObjectSystemObject && a->mSelector == kAudioHardwarePropertyDevices) {
    UInt32 room = *n;
    OSStatus r = AudioObjectGetPropertyData(o, a, qn, q, n, data);
    if (r == noErr && *n + sizeof(AudioDeviceID) <= room) {
      *(AudioDeviceID *)((char *)data + *n) = ALIAS;
      *n += sizeof(AudioDeviceID);
    }
    return r;
  }
  if (ms >= 0 && a->mSelector == kAudioDevicePropertyLatency && *n >= sizeof(UInt32)) {
    *(UInt32 *)data = (UInt32)(ms * rate_of(real_of(o)) / 1000 + 0.5);  // the same selector is used for streams
    AudioObjectPropertyAddress cls = {kAudioObjectPropertyClass, kAudioObjectPropertyScopeGlobal, 0};
    AudioClassID c = 0;
    UInt32 cn = sizeof c;
    AudioObjectGetPropertyData(real_of(o), &cls, 0, NULL, &cn, &c);
    if (c == kAudioStreamClassID) *(UInt32 *)data = 0;
    *n = sizeof(UInt32);
    return noErr;
  }
  return AudioObjectGetPropertyData(real_of(o), a, qn, q, n, data);
}
static OSStatus my_size(AudioObjectID o, const AudioObjectPropertyAddress *a, UInt32 qn, const void *q, UInt32 *n) {
  OSStatus r = AudioObjectGetPropertyDataSize(real_of(o), a, qn, q, n);
  if (r == noErr && o == kAudioObjectSystemObject && a->mSelector == kAudioHardwarePropertyDevices) *n += sizeof(AudioDeviceID);
  return r;
}
static Boolean my_has(AudioObjectID o, const AudioObjectPropertyAddress *a) { return AudioObjectHasProperty(real_of(o), a); }
static OSStatus my_set(AudioObjectID o, const AudioObjectPropertyAddress *a, UInt32 qn, const void *q, UInt32 n, const void *d) {
  return AudioObjectSetPropertyData(real_of(o), a, qn, q, n, d);
}

static NSMutableArray *listeners;  // of blocks taking (selector); guarded by itself
static OSStatus my_listen(AudioObjectID o, const AudioObjectPropertyAddress *a, dispatch_queue_t q, AudioObjectPropertyListenerBlock b) {
  AudioObjectPropertyAddress addr = *a;
  void (^fire)(AudioObjectPropertySelector) = ^(AudioObjectPropertySelector s) {
    if (s == addr.mSelector) dispatch_async(q ?: dispatch_get_global_queue(0, 0), ^{ b(1, &addr); });
  };
  @synchronized(listeners) {
    [listeners addObject:@[ @(o), (id)b, fire ]];
  }
  return AudioObjectAddPropertyListenerBlock(real_of(o), a, q, b);
}
static OSStatus my_unlisten(AudioObjectID o, const AudioObjectPropertyAddress *a, dispatch_queue_t q, AudioObjectPropertyListenerBlock b) {
  @synchronized(listeners) {
    for (NSArray *l in [listeners copy])
      if ([l[0] unsignedIntValue] == o && l[1] == (id)b) [listeners removeObject:l];
  }
  return AudioObjectRemovePropertyListenerBlock(real_of(o), a, q, b);
}
static void fire(AudioObjectPropertySelector s) {
  NSArray *all;
  @synchronized(listeners) {
    all = [listeners copy];
  }
  for (NSArray *l in all) ((void (^)(AudioObjectPropertySelector))l[2])(s);
}

// ---- The sound
typedef struct {
  uint64_t at;
  double delay;
  int marker;
} onset;
static onset ring[4096];
static atomic_uint ring_n;
// The audio sinks' units: while the sound moves to another output there are two, each with its own callback.
typedef struct {
  AudioUnit unit;
  AURenderCallbackStruct cb;
  AudioStreamBasicDescription fmt;
} sink_unit;
static sink_unit sinks[256];
static atomic_int nsinks;
static _Atomic(sink_unit *) newest;  // the one listened to
// AVSYNC_GONE=1: the output the sound leaves is gone at once, as when headphones are switched off: its unit is not asked
// for sound any more, so the clock of its sink stands still.
static _Atomic(sink_unit *) gone;
static uint64_t quiet;  // frames of silence so far
// The tone being read: its onset, frames since, and the periods between its upward zero crossings.
static onset tone;
static BOOL in_tone;
static double since, last_up, before, periods[256];
static int ups;
static int by_size(const void *a, const void *b) { return (*(const double *)a > *(const double *)b) - (*(const double *)a < *(const double *)b); }
static void hear(double v, uint64_t at, double rate) {
  if (fabs(v) > 0.2) {
    if (quiet > rate * 0.25) {
      tone = (onset){at, atomic_load(&delay_ms), -1};
      in_tone = YES;
      since = 0;
      ups = -1;
    }
    quiet = 0;
  } else quiet++;
  if (!in_tone) return;
  if (since > 0 && before < 0 && v >= 0) {
    double up = since - v / (v - before);
    if (ups >= 0 && ups < 256) periods[ups] = up - last_up;
    if (ups < 256) ups++;
    last_up = up;
  }
  before = v;
  // Pitch over 40 ms (at speed 2 the tone lasts 50): marker k is 400 + 40k Hz. The median period, since scaletempo
  // joins pieces of the tone. The onset itself is not moved by the time this takes.
  if (++since < rate * 0.04) return;
  in_tone = NO;
  if (ups > 0) {
    qsort(periods, (size_t)ups, sizeof periods[0], by_size);
    tone.marker = (int)lround((rate / periods[ups / 2] - 400) / 40);
  }
  unsigned k = atomic_load(&ring_n);
  ring[k % 4096] = tone;
  atomic_store(&ring_n, k + 1);
}
static OSStatus render(void *ctx, AudioUnitRenderActionFlags *fl, const AudioTimeStamp *ts, UInt32 bus, UInt32 frames, AudioBufferList *io) {
  sink_unit *me = ctx;
  AudioStreamBasicDescription fmt = me->fmt;
  if (me == atomic_load(&gone)) {
    for (UInt32 b = 0; io && b < io->mNumberBuffers; b++) memset(io->mBuffers[b].mData, 0, io->mBuffers[b].mDataByteSize);
    return noErr;
  }
  OSStatus r = me->cb.inputProc(me->cb.inputProcRefCon, fl, ts, bus, frames, io);
  if (!io || !io->mNumberBuffers || !io->mBuffers[0].mData || !fmt.mBytesPerFrame) return r;
  UInt32 n = io->mBuffers[0].mDataByteSize / fmt.mBytesPerFrame;
  BOOL f32 = fmt.mFormatFlags & kAudioFormatFlagIsFloat;
  const char *p = io->mBuffers[0].mData;
  for (UInt32 i = 0; i < n && me == atomic_load(&newest); i++, p += fmt.mBytesPerFrame) {
    double v = f32 ? *(const float *)p : fmt.mBitsPerChannel == 16 ? *(const int16_t *)p / 32768.0 : *(const int32_t *)p / 2147483648.0;
    if (ts->mFlags & kAudioTimeStampHostTimeValid) hear(v, host_ns(ts->mHostTime) + (uint64_t)(i * 1e9 / fmt.mSampleRate), fmt.mSampleRate);
  }
  for (UInt32 b = 0; b < io->mNumberBuffers; b++) memset(io->mBuffers[b].mData, 0, io->mBuffers[b].mDataByteSize);
  return r;
}
static OSStatus my_au_set(AudioUnit u, AudioUnitPropertyID id, AudioUnitScope s, AudioUnitElement e, const void *d, UInt32 n) {
  if (id == kAudioOutputUnitProperty_CurrentDevice && d) {
    AudioDeviceID dev = real_of(*(const AudioDeviceID *)d);
    return AudioUnitSetProperty(u, id, s, e, &dev, sizeof dev);
  }
  if (id == kAudioUnitProperty_SetRenderCallback && d) {
    AURenderCallbackStruct cb = *(const AURenderCallbackStruct *)d;
    // The audio sink's only: GStreamer's AAC decoder (atdec) drives an AudioQueue, which has units of its own.
    Dl_info from;
    if (cb.inputProc && dladdr((void *)(uintptr_t)cb.inputProc, &from) && from.dli_fname && strstr(from.dli_fname, "osxaudio")) {
      int k = 0, have = atomic_load(&nsinks);  // one thread at a time sets callbacks
      while (k < have && sinks[k].unit != u) k++;
      if (k == 256) return AudioUnitSetProperty(u, id, s, e, d, n);
      UInt32 fn = sizeof sinks[k].fmt;
      AudioUnitGetProperty(u, kAudioUnitProperty_StreamFormat, kAudioUnitScope_Input, 0, &sinks[k].fmt, &fn);
      sinks[k].unit = u;
      if (atomic_load(&gone) == &sinks[k]) atomic_store(&gone, NULL);  // a new sink at the old one's address
      sinks[k].cb = cb;
      if (k == have) atomic_store(&nsinks, have + 1);
      atomic_store(&newest, &sinks[k]);
      cb = (AURenderCallbackStruct){render, &sinks[k]};
    }
    return AudioUnitSetProperty(u, id, s, e, &cb, n);
  }
  return AudioUnitSetProperty(u, id, s, e, d, n);
}

INTERPOSE(my_get, AudioObjectGetPropertyData);
INTERPOSE(my_size, AudioObjectGetPropertyDataSize);
INTERPOSE(my_has, AudioObjectHasProperty);
INTERPOSE(my_set, AudioObjectSetPropertyData);
INTERPOSE(my_listen, AudioObjectAddPropertyListenerBlock);
INTERPOSE(my_unlisten, AudioObjectRemovePropertyListenerBlock);
INTERPOSE(my_au_set, AudioUnitSetProperty);

// ---- The picture
static pthread_mutex_t mu = PTHREAD_MUTEX_INITIALIZER;
static CMTimebaseRef clock_;  // the layer's clock, retained
static struct {
  int64_t pts;
  int marker;
  BOOL seen_waiting;
} pend[64];
static int npend;
static BOOL was_white = YES;
static uint64_t flushed;  // when the layer was last flushed, until its next frame

static IMP orig_enqueue, orig_flush, orig_tb;
static void my_tb(id self, SEL c, CMTimebaseRef t) {
  pthread_mutex_lock(&mu);
  if (clock_) CFRelease(clock_);
  clock_ = t ? (CMTimebaseRef)CFRetain(t) : NULL;
  npend = 0;
  pthread_mutex_unlock(&mu);
  ((void (*)(id, SEL, CMTimebaseRef))orig_tb)(self, c, t);
}
static void my_flush(id self, SEL c) {
  pthread_mutex_lock(&mu);
  npend = 0;
  flushed = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
  pthread_mutex_unlock(&mu);
  ((void (*)(id, SEL))orig_flush)(self, c);
}
static void my_enqueue(id self, SEL c, CMSampleBufferRef sb) {
  CVPixelBufferRef pb = CMSampleBufferGetImageBuffer(sb);
  pthread_mutex_lock(&mu);
  if (flushed) {
    uint64_t now = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
    fprintf(out, "F %llu %.1f\n", now, (now - flushed) / 1e6);
    flushed = 0;
  }
  pthread_mutex_unlock(&mu);
  if (pb && CVPixelBufferLockBaseAddress(pb, kCVPixelBufferLock_ReadOnly) == kCVReturnSuccess) {
    size_t bpr = CVPixelBufferGetBytesPerRowOfPlane(pb, 0);
    const uint8_t *y = CVPixelBufferGetBaseAddressOfPlane(pb, 0);
    size_t w = CVPixelBufferGetWidth(pb), h = CVPixelBufferGetHeight(pb);
    BOOL white = y && y[bpr * (h / 4) + w / 2] > 128;
    int marker = 0;
    for (size_t b = 0; white && b < 7; b++) marker |= (y[bpr * (h * 3 / 4) + w * (2 * b + 1) / 14] > 128) << b;
    CVPixelBufferUnlockBaseAddress(pb, kCVPixelBufferLock_ReadOnly);
    if (white && !was_white) {
      pthread_mutex_lock(&mu);
      if (npend < 64) {
        pend[npend].pts = CMTimeConvertScale(CMSampleBufferGetPresentationTimeStamp(sb), 1000000000, kCMTimeRoundingMethod_Default).value;
        pend[npend].marker = marker;
        pend[npend++].seen_waiting = NO;
      }
      pthread_mutex_unlock(&mu);
    }
    was_white = white;
  }
  ((void (*)(id, SEL, CMSampleBufferRef))orig_enqueue)(self, c, sb);
}

static void *poll_thread(void *x) {
  unsigned done = 0;
  uint64_t next_ctl = 0;
  const char *ctl = getenv("AVSYNC_CTL");
  for (;;) {
    pthread_mutex_lock(&mu);
    if (npend && clock_ && CMTimebaseGetRate(clock_) > 0) {
      int64_t t = CMTimeConvertScale(CMTimebaseGetTime(clock_), 1000000000, kCMTimeRoundingMethod_Default).value;
      uint64_t now = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
      for (int i = 0; i < npend;) {
        if (t < pend[i].pts) {
          pend[i++].seen_waiting = YES;
          continue;
        }
        BOOL late = !pend[i].seen_waiting;
        fprintf(out, "V %llu %d %d\n", late ? now : now - (uint64_t)(t - pend[i].pts), pend[i].marker, late);
        memmove(&pend[i], &pend[i + 1], sizeof pend[0] * (size_t)(--npend - i));
      }
    }
    pthread_mutex_unlock(&mu);
    for (; done < atomic_load(&ring_n); done++) {
      double d = ring[done % 4096].delay;
      fprintf(out, "A %llu %d %.3f\n", ring[done % 4096].at, ring[done % 4096].marker, d < 0 ? delay_now() : d);
    }
    uint64_t now = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
    if (ctl && now >= next_ctl) {
      next_ctl = now + 20000000;
      FILE *f = fopen(ctl, "r");
      char w[32] = "";
      int al = 0;
      if (f && fscanf(f, "%31s %d", w, &al) == 2) {
        double ms = w[0] == '-' ? -1 : atof(w);
        BOOL d = atomic_exchange(&delay_ms, ms) != ms, o = atomic_exchange(&aliased, al) != al;
        if (o && getenv("AVSYNC_GONE")) atomic_store(&gone, atomic_load(&newest));
        if (o) fire(kAudioHardwarePropertyDefaultOutputDevice);
        if (d) fire(kAudioDevicePropertyLatency);
      }
      if (f) fclose(f);
    }
    fflush(out);
    usleep(500);
  }
}

static IMP wrap(Class c, SEL s, IMP mine) {
  Method m = class_getInstanceMethod(c, s);
  IMP was = method_getImplementation(m);
  if (!class_addMethod(c, s, mine, method_getTypeEncoding(m))) method_setImplementation(m, mine);
  return was;
}

__attribute__((constructor)) static void start(void) {
  listeners = [NSMutableArray new];
  const char *log = getenv("AVSYNC_LOG");
  if (!log || !(out = fopen(log, "a"))) return;
  if (getprogname() && !NSClassFromString(@"AVSampleBufferVideoRenderer")) return;
  orig_enqueue = wrap(NSClassFromString(@"AVSampleBufferVideoRenderer"), @selector(enqueueSampleBuffer:), (IMP)my_enqueue);
  orig_flush = wrap(NSClassFromString(@"AVSampleBufferVideoRenderer"), @selector(flush), (IMP)my_flush);
  orig_tb = wrap(AVSampleBufferDisplayLayer.class, @selector(setControlTimebase:), (IMP)my_tb);
  pthread_t t;
  pthread_create(&t, NULL, poll_thread, NULL);
}
