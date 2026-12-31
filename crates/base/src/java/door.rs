//! What Java calls: its listeners and answers, each a function of ours. For whatever is only an interface Java itself
//! makes something that has it (`java.lang.reflect.Proxy`); what is a class needs one of our own, and there is one:
//! `VeyloDoor.java`, which knows its number and nothing else.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::{called, came, Global, Java, Object, Value};
use crate::error::{Context, Result};

const CLASS: &str = "dev/veylo/nativeapp/VeyloDoor";

/// What is done when it is called: the method's name, and what came with it.
type Heard = dyn for<'a> Fn(Java<'a>, &str, &[Option<Object<'a>>]) -> Result<Option<Object<'a>>>
    + Send
    + Sync;
static DOORS: Mutex<BTreeMap<i64, Arc<Heard>>> = Mutex::new(BTreeMap::new());
fn doors() -> MutexGuard<'static, BTreeMap<i64, Arc<Heard>>> {
    DOORS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Something Java can call. Once it is dropped nobody hears of what Java still calls.
#[derive(Debug)]
pub struct Door {
    which: i64,
    object: Global,
}
impl Door {
    /// Something with these interfaces. (Numbers come as Java's objects: `Java::plain` reads them.)
    pub fn new<F>(java: Java<'_>, interfaces: &[&str], heard: F) -> Result<Self>
    where
        F: for<'a> Fn(Java<'a>, &str, &[Option<Object<'a>>]) -> Result<Option<Object<'a>>>
            + Send
            + Sync
            + 'static,
    {
        Self::made(java, heard, |java, door| {
            let classes = interfaces.iter().map(|name| java.class(name));
            let classes = classes.collect::<Result<Vec<_>>>()?;
            let of = "java/lang/Class.getClassLoader()Ljava/lang/ClassLoader;";
            let loader = java.call(java.class(CLASS)?, of, &[])?;
            let new = "java/lang/reflect/Proxy.newProxyInstance(Ljava/lang/ClassLoader;[Ljava/lang/Class;\
                       Ljava/lang/reflect/InvocationHandler;)Ljava/lang/Object;";
            let classes = java.list("java/lang/Class", &classes)?;
            let made = java.call_static(new, &[loader, classes.into(), door.into()])?;
            made.object().context("Java made no listener")
        })
    }
    /// A `BroadcastReceiver`: what comes with a call is a context and an intent.
    pub fn receiver<F>(java: Java<'_>, heard: F) -> Result<Self>
    where
        F: for<'a> Fn(Java<'a>, Object<'a>, Object<'a>) -> Result<()> + Send + Sync + 'static,
    {
        Self::made(
            java,
            move |java, _, with| {
                if let [Some(context), Some(intent)] = with {
                    heard(java, *context, *intent)?;
                }
                Ok(None)
            },
            |_, door| Ok(door),
        )
    }
    fn made<F>(
        java: Java<'_>,
        heard: F,
        seen: impl for<'a> FnOnce(Java<'a>, Object<'a>) -> Result<Object<'a>>,
    ) -> Result<Self>
    where
        F: for<'a> Fn(Java<'a>, &str, &[Option<Object<'a>>]) -> Result<Option<Object<'a>>>
            + Send
            + Sync
            + 'static,
    {
        static NEXT: AtomicI64 = AtomicI64::new(1);
        let which = NEXT.fetch_add(1, Ordering::Relaxed);
        let door = java.make("dev/veylo/nativeapp/VeyloDoor.<init>(J)V", &[which.into()])?;
        let object = Global::new(java, seen(java, door)?)?;
        doors().insert(which, Arc::new(heard));
        Ok(Self { which, object })
    }
    pub fn get<'a>(&self, java: Java<'a>) -> Result<Object<'a>> {
        self.object.get(java)
    }
}
impl Drop for Door {
    fn drop(&mut self) {
        let heard = doors().remove(&self.which);
        // (What it holds may have doors of its own.)
        drop(heard);
    }
}

fn open<'a>(
    java: Java<'a>,
    door: Object<'a>,
    name: &str,
    with: &[Option<Object<'a>>],
) -> Result<Option<Object<'a>>> {
    let which = java.long_number(door, "dev/veylo/nativeapp/VeyloDoor.which:J")?;
    let heard = doors().get(&which).cloned();
    heard.map_or(Ok(None), |heard| heard(java, name, with))
}
unsafe extern "system" fn invoke(
    table: *mut c_void,
    this: *mut c_void,
    proxy: *mut c_void,
    method: *mut c_void,
    with: *mut c_void,
) -> *mut c_void {
    let answer = |java: Java<'_>| {
        // SAFETY: what came with the call.
        let (this, proxy, method, with) =
            unsafe { (came(this), came(proxy), came(method), came(with)) };
        let (this, method) = (this.context("no door")?, method.context("no method")?);
        let name = "java/lang/reflect/Method.getName()Ljava/lang/String;";
        let name = java.read_value(java.call(method, name, &[])?);
        let name = name.context("a method without a name")?;
        let many = with.map_or(0, |with| java.many(with));
        let with = (0..many).map(|at| with.map_or(Ok(None), |with| java.one_of(with, at)));
        let with = with.collect::<Result<Vec<_>>>()?;
        // What everything of Java's can say of itself.
        let answer = match (&*name, &with[..]) {
            ("hashCode", []) => {
                let which = java.long_number(this, "dev/veylo/nativeapp/VeyloDoor.which:J")?;
                java.boxed((which as i32).into())?
            }
            ("toString", []) => Some(java.text(CLASS)?),
            ("equals", [other]) => {
                let same = proxy.zip(*other);
                java.boxed(
                    same.is_some_and(|(one, other)| java.is_same(one, other))
                        .into(),
                )?
            }
            _ => open(java, this, &name, &with)?,
        };
        Ok(answer.map_or(std::ptr::null_mut(), Object::as_ptr))
    };
    // SAFETY: what came with the call.
    unsafe { called(table, std::ptr::null_mut(), answer) }
}
unsafe extern "system" fn receive(
    table: *mut c_void,
    this: *mut c_void,
    context: *mut c_void,
    intent: *mut c_void,
) {
    // SAFETY: what came with the call.
    unsafe {
        called(table, (), |java| {
            let this = came(this).context("no door")?;
            open(java, this, "onReceive", &[came(context), came(intent)]).map(|_| ())
        });
    }
}
pub fn register(java: Java<'_>) -> Result<()> {
    let kinds =
        c"(Ljava/lang/Object;Ljava/lang/reflect/Method;[Ljava/lang/Object;)Ljava/lang/Object;";
    let heard = c"(Landroid/content/Context;Landroid/content/Intent;)V";
    let methods = [
        (c"invoke", kinds, invoke as *const c_void),
        (c"onReceive", heard, receive as *const c_void),
    ];
    // SAFETY: each function takes and gives what its kinds say.
    unsafe { java.register(CLASS, &methods) }
}

impl<'a> Java<'a> {
    /// A number or a truth as an object, which is how it goes to and comes from a [`Door`].
    pub fn boxed(&self, value: Value<'_>) -> Result<Option<Object<'a>>> {
        let line = match value {
            Value::Truth(_) => "java/lang/Boolean.valueOf(Z)Ljava/lang/Boolean;",
            Value::Int(_) => "java/lang/Integer.valueOf(I)Ljava/lang/Integer;",
            Value::Long(_) => "java/lang/Long.valueOf(J)Ljava/lang/Long;",
            _ => crate::bail!("not a number"),
        };
        Ok(self.call_static(line, &[value])?.object())
    }
    /// The number in such an object.
    pub fn plain(&self, object: Option<Object<'_>>) -> Result<i64> {
        let object = object.context("no number")?;
        let long = "java/lang/Number.longValue()J";
        Ok(self.call(object, long, &[])?.long())
    }
}
