//! 链接：收系统递来的链接；查、改“某个协议由哪个应用处理”。

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSApplication, NSApplicationDelegate, NSWorkspace};
use objc2_foundation::{NSArray, NSError, NSString, NSURL};

struct Ivars {
    got: Box<dyn Fn(Vec<String>)>,
}

define_class!(
    // SAFETY: NSObject 可以被子类化；这个类只多了一个方法，不实现 `Drop`。
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    struct Delegate;

    // SAFETY: 这个协议没有必须实现的方法。
    unsafe impl NSObjectProtocol for Delegate {}

    // SAFETY: 只实现了一个可选方法，签名和协议里声明的一致。
    unsafe impl NSApplicationDelegate for Delegate {
        #[unsafe(method(application:openURLs:))]
        fn open_urls(&self, _application: &NSApplication, urls: &NSArray<NSURL>) {
            let texts = urls
                .iter()
                .filter_map(|url| Some(url.absoluteString()?.to_string()))
                .collect();
            (self.ivars().got)(texts);
        }
    }
);

/// 留着它，链接才收得到：应用对自己的代理只留弱引用。
pub struct Inbox {
    _delegate: Retained<Delegate>,
}

/// 系统把链接递给这个进程时调 `got`（在主线程上，一次可以有好几个）。
/// 要在应用开始跑之前调用：启动我们的那个链接是在启动过程中递来的。
pub fn listen(
    mtm: MainThreadMarker,
    app: &NSApplication,
    got: impl Fn(Vec<String>) + 'static,
) -> Inbox {
    let this = Delegate::alloc(mtm).set_ivars(Ivars { got: Box::new(got) });
    // SAFETY: `init` 是 NSObject 的指定初始化方法。
    let delegate: Retained<Delegate> = unsafe { msg_send![super(this), init] };
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    Inbox {
        _delegate: delegate,
    }
}

fn probe_url(scheme: &str) -> Option<Retained<NSURL>> {
    NSURL::URLWithString(&NSString::from_str(&format!("{scheme}://x")))
}

/// 现在系统把 `scheme://…` 交给哪个应用。只是问，不改任何东西。
pub fn handler_of(scheme: &str) -> Option<PathBuf> {
    let url = probe_url(scheme)?;
    let app = NSWorkspace::sharedWorkspace().URLForApplicationToOpenURL(&url)?;
    Some(PathBuf::from(app.path()?.to_string()))
}

/// 声明了自己能处理 `scheme://…` 的应用，全部。
pub fn candidates_for(scheme: &str) -> Vec<PathBuf> {
    let Some(url) = probe_url(scheme) else {
        return Vec::new();
    };
    NSWorkspace::sharedWorkspace()
        .URLsForApplicationsToOpenURL(&url)
        .iter()
        .filter_map(|app| Some(PathBuf::from(app.path()?.to_string())))
        .collect()
}

/// 让系统以后把 `scheme://…` 交给 `app`。等系统答复，最多等 `limit`。
pub fn set_handler(app: &Path, scheme: &str, limit: Duration) -> Result<(), String> {
    let path = app
        .to_str()
        .ok_or_else(|| format!("{} is not valid UTF-8", app.display()))?;
    let url = NSURL::fileURLWithPath(&NSString::from_str(path));
    let (tell, told) = mpsc::channel::<Option<String>>();
    let done = RcBlock::new(move |error: *mut NSError| {
        // SAFETY: 系统给的要么是空指针，要么是这次回调期间有效的 NSError。
        let why = unsafe { error.as_ref() }.map(|error| error.localizedDescription().to_string());
        let _ = tell.send(why);
    });
    NSWorkspace::sharedWorkspace()
        .setDefaultApplicationAtURL_toOpenURLsWithScheme_completionHandler(
            &url,
            &NSString::from_str(scheme),
            Some(&done),
        );
    match told.recv_timeout(limit) {
        Ok(None) => Ok(()),
        Ok(Some(why)) => Err(why),
        Err(_) => Err(format!(
            "The system did not answer within {} seconds",
            limit.as_secs()
        )),
    }
}
