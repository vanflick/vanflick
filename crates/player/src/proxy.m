// The proxy macOS would use for one address, from the system's network settings (System Settings > Network > Details >
// Proxies): CFNetworkCopySystemProxySettings, then CFNetworkCopyProxiesForURL, which applies the exceptions list and
// "Exclude simple hostnames". A proxy auto-configuration file (PAC, by address or as a script) is run with CFNetwork's
// own PAC engine on the calling thread's run loop, bounded in time. net.rs calls this and caches the answers.
#import <CFNetwork/CFNetwork.h>
#import <Foundation/Foundation.h>

static void copy_out(NSString *s, char *buf, size_t n) {
    if (!buf || n == 0) return;
    const char *u = s.UTF8String ?: "";
    strlcpy(buf, u, n);
}

typedef struct {
    CFArrayRef proxies;
    CFErrorRef error;
    bool done;
} PacResult;

static void pac_done(void *client, CFArrayRef proxies, CFErrorRef error) {
    PacResult *r = client;
    if (error) r->error = (CFErrorRef)CFRetain(error);
    else if (proxies) r->proxies = (CFArrayRef)CFRetain(proxies);
    r->done = true;
    CFRunLoopStop(CFRunLoopGetCurrent());
}

// Runs the PAC entry `p` for `target`. Returns the proxies it names (retained) or NULL with *why set.
static CFArrayRef run_pac(NSDictionary *p, NSURL *target, NSString **why) {
    PacResult r = {NULL, NULL, false};
    CFStreamClientContext ctx = {0, &r, NULL, NULL, NULL};
    CFRunLoopSourceRef src = NULL;
    NSString *type = p[(__bridge NSString *)kCFProxyTypeKey];
    if ([type isEqualToString:(__bridge NSString *)kCFProxyTypeAutoConfigurationURL]) {
        NSURL *pac = p[(__bridge NSString *)kCFProxyAutoConfigurationURLKey];
        if (!pac) {
            *why = @"the PAC entry has no address";
            return NULL;
        }
        src = CFNetworkExecuteProxyAutoConfigurationURL((__bridge CFURLRef)pac, (__bridge CFURLRef)target, pac_done, &ctx);
    } else {
        NSString *js = p[(__bridge NSString *)kCFProxyAutoConfigurationJavaScriptKey];
        if (!js) {
            *why = @"the PAC entry has no script";
            return NULL;
        }
        src = CFNetworkExecuteProxyAutoConfigurationScript((__bridge CFStringRef)js, (__bridge CFURLRef)target, pac_done, &ctx);
    }
    if (!src) {
        *why = @"CFNetwork could not run the PAC file";
        return NULL;
    }
    CFStringRef mode = CFSTR("vanflick.pac");
    CFRunLoopAddSource(CFRunLoopGetCurrent(), src, mode);
    CFAbsoluteTime until = CFAbsoluteTimeGetCurrent() + 10.0;
    while (!r.done && CFAbsoluteTimeGetCurrent() < until) {
        CFRunLoopRunInMode(mode, until - CFAbsoluteTimeGetCurrent(), false);
    }
    CFRunLoopRemoveSource(CFRunLoopGetCurrent(), src, mode);
    CFRunLoopSourceInvalidate(src);
    CFRelease(src);
    if (!r.done) {
        *why = @"the PAC file gave no answer within 10 s";
        return NULL;
    }
    if (r.error) {
        *why = [NSString stringWithFormat:@"the PAC file failed: %@", CFBridgingRelease(CFErrorCopyDescription(r.error))];
        CFRelease(r.error);
        if (r.proxies) CFRelease(r.proxies);
        return NULL;
    }
    return r.proxies;
}

// The first entry of `list` that names a usable route: 1 and the proxy URL in `out` (empty for a direct connection),
// 0 when none does.
static int first_route(NSArray *list, char *out, size_t outlen) {
    for (NSDictionary *p in list) {
        NSString *type = p[(__bridge NSString *)kCFProxyTypeKey];
        if ([type isEqualToString:(__bridge NSString *)kCFProxyTypeNone]) {
            copy_out(@"", out, outlen);
            return 1;
        }
        NSString *scheme = nil;
        // A "secure web proxy" (HTTPS) in macOS's settings is a CONNECT proxy spoken to in plain HTTP, like a web proxy.
        if ([type isEqualToString:(__bridge NSString *)kCFProxyTypeHTTP] ||
            [type isEqualToString:(__bridge NSString *)kCFProxyTypeHTTPS])
            scheme = @"http";
        else if ([type isEqualToString:(__bridge NSString *)kCFProxyTypeSOCKS])
            scheme = @"socks5";
        if (!scheme) continue;
        NSString *host = p[(__bridge NSString *)kCFProxyHostNameKey];
        NSNumber *port = p[(__bridge NSString *)kCFProxyPortNumberKey];
        if (host.length == 0) continue;
        BOOL v6 = [host containsString:@":"];
        NSString *url = port ? [NSString stringWithFormat:(v6 ? @"%@://[%@]:%@" : @"%@://%@:%@"), scheme, host, port]
                             : [NSString stringWithFormat:(v6 ? @"%@://[%@]" : @"%@://%@"), scheme, host];
        copy_out(url, out, outlen);
        return 1;
    }
    return 0;
}

// For `url`: returns 1 with the proxy URL in `out` ("" for a direct connection) and how it was decided in `how`
// ("system settings", or "system settings (PAC <address>)"); returns 0 with the reason in `how` when it could not be
// decided.
int vf_system_proxy(const char *url, char *out, size_t outlen, char *how, size_t howlen) {
    @autoreleasepool {
        copy_out(@"", out, outlen);
        NSURL *target = [NSURL URLWithString:[NSString stringWithUTF8String:url ?: ""]];
        if (!target) {
            copy_out(@"not an address", how, howlen);
            return 0;
        }
        NSDictionary *settings = CFBridgingRelease(CFNetworkCopySystemProxySettings());
        if (!settings) {
            copy_out(@"the system has no proxy settings to read", how, howlen);
            return 0;
        }
        NSArray *list = CFBridgingRelease(CFNetworkCopyProxiesForURL((__bridge CFURLRef)target, (__bridge CFDictionaryRef)settings));
        NSString *source = @"system settings";
        for (NSDictionary *p in list) {
            NSString *type = p[(__bridge NSString *)kCFProxyTypeKey];
            BOOL byURL = [type isEqualToString:(__bridge NSString *)kCFProxyTypeAutoConfigurationURL];
            BOOL byScript = [type isEqualToString:(__bridge NSString *)kCFProxyTypeAutoConfigurationJavaScript];
            if (!byURL && !byScript) continue;
            NSString *why = nil;
            NSArray *got = CFBridgingRelease(run_pac(p, target, &why));
            NSString *where = byURL ? [p[(__bridge NSString *)kCFProxyAutoConfigurationURLKey] absoluteString] : @"script";
            if (!got) {
                copy_out([NSString stringWithFormat:@"system settings (PAC %@): %@", where, why], how, howlen);
                return 0;
            }
            copy_out([NSString stringWithFormat:@"system settings (PAC %@)", where], how, howlen);
            if (first_route(got, out, outlen)) return 1;
            copy_out([NSString stringWithFormat:@"system settings (PAC %@) named no proxy this app can use", where], how, howlen);
            return 0;
        }
        copy_out(source, how, howlen);
        if (first_route(list, out, outlen)) return 1;
        if (list.count == 0) return 1; // nothing configured: a direct connection
        copy_out(@"the system settings name no proxy this app can use", how, howlen);
        return 0;
    }
}
