use super::*;

#[test]
fn what_goes_to_a_method_is_what_it_takes() {
    let kinds = "(Landroid/app/Activity;Ljava/lang/String;JZF[B)V";
    let fits = [
        Value::Object(None),
        Value::Object(None),
        7_i64.into(),
        true.into(),
        1_f32.into(),
        Value::Object(None),
    ];
    assert!(arguments(kinds, &fits).is_ok_and(|all| all.len() == 6));
    assert!(arguments(kinds, &fits[..5]).is_err());
    assert!(arguments("(I)I", &[7_i64.into()]).is_err());
    assert!(arguments("()V", &[]).is_ok() && arguments("()V", &[1.into()]).is_err());
    assert_eq!(
        (comes_from(kinds), comes_from("()[B"), comes_from("(I)J")),
        (b'V', b'[', b'J')
    );
}

#[test]
fn a_line_says_class_name_and_kinds() {
    let line = "30 android/view/WindowInsets$Type.systemBars()I";
    let name = names::parse(line).unwrap();
    assert_eq!(
        (name.since, name.class),
        (30, "android/view/WindowInsets$Type")
    );
    assert_eq!((name.name, name.kinds), ("systemBars", "()I"));
    let name = names::parse("android/graphics/Insets.top:I").unwrap();
    assert_eq!((name.since, name.name, name.kinds), (0, "top", "I"));
    let name = names::parse("android/content/Intent.<init>(Ljava/lang/String;)V").unwrap();
    assert_eq!((name.name, name.kinds), ("<init>", "(Ljava/lang/String;)V"));
    assert!(
        names::parse("android/view/View").is_none() && names::parse("x android/a.b()V").is_none()
    );
}

/// With a Java of this computer (`JAVA_HOME`): everything that is asked through its table of functions, whose places
/// nobody else checks, and what it calls. The few classes of Android that takes are made up here.
#[cfg(target_os = "linux")]
#[test]
fn a_real_java_understands_all_of_it() {
    use crate::library::Library;
    use std::sync::atomic::AtomicI32;
    use std::sync::Arc;

    let home = std::env::var_os("JAVA_HOME").map(std::path::PathBuf::from);
    // (One that was taken away leaves its name behind.)
    let Some(home) = home.filter(|home| home.is_dir()) else {
        return eprintln!("No Java at JAVA_HOME: not tried");
    };
    let folder = crate::temp::folder().unwrap();
    let door = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../apps/veylo/android/java/dev/veylo/nativeapp/VeyloDoor.java"
    ));
    let sources = [
        ("VeyloDoor", door),
        (
            "Context",
            "package android.content; public class Context { int calls; \
             public Object getSystemService(String name) { return name + \"!\"; } \
             public ClassLoader getClassLoader() { return Context.class.getClassLoader(); } }",
        ),
        ("Intent", "package android.content; public class Intent {}"),
        (
            "BroadcastReceiver",
            "package android.content; public abstract class BroadcastReceiver { \
             public abstract void onReceive(Context context, Intent intent); }",
        ),
        (
            "Build",
            "package android.os; public class Build { public static class VERSION { \
             public static int SDK_INT = 34; } }",
        ),
        (
            "Trial",
            "package dev.veylo.nativeapp; import android.content.*; public class Trial extends Context { \
             public int number = 5; public String word = \"part\"; public static long twice(int one, long two, boolean three, float four) \
             { return one + two * 10 + (three ? 100 : 0) + (long) (four * 1000); } \
             public String getName() { return \"child\"; } public boolean isIt() { return false; } \
             public float half(int of) { return of / 2f; } \
             public static Object ask(java.util.function.BiFunction<Object, Object, Object> of) \
             { return of.apply(41, \"with\"); } \
             public static boolean same(Object one) { return one.equals(one) && !one.equals(null) \
             && one.hashCode() == one.hashCode() && one.toString() != null; } \
             public static void send(BroadcastReceiver to) { to.onReceive(new Trial(), new Intent()); } \
             public static class Child extends Trial { public boolean isIt() { return true; } } }",
        ),
    ];
    let mut javac = std::process::Command::new(home.join("bin/javac"));
    javac.arg("-d").arg(folder.path());
    for (name, source) in sources {
        let file = folder.path().join(name).with_extension("java");
        std::fs::write(&file, source).unwrap();
        javac.arg(file);
    }
    assert!(javac.status().unwrap().success());

    #[repr(C)]
    struct Wish(*const c_char, *mut c_void);
    #[repr(C)]
    struct Wishes(i32, i32, *const Wish, u8);
    type Create =
        unsafe extern "system" fn(*mut *mut Machine, *mut *mut Table, *const Wishes) -> i32;
    let place = names::c(&format!("-Djava.class.path={}", folder.path().display()));
    let wishes = [
        Wish(place.as_ptr(), null_mut()),
        Wish(c"-Xcheck:jni".as_ptr(), null_mut()),
    ];
    let wishes = Wishes(0x0001_0006, 2, wishes.as_ptr(), 0);
    let (mut machine, mut first) = (null_mut(), null_mut());
    // SAFETY: Java's own library, and a machine made as its papers say.
    unsafe {
        let library = home.join("lib/server/libjvm.so");
        let library = Library::open(library.to_str().unwrap()).unwrap();
        let create: Create = library.get("JNI_CreateJavaVM").unwrap();
        assert_eq!(create(&mut machine, &mut first, &wishes), 0);
        MACHINE.store(machine, Ordering::Release);
        let java = Java(first, PhantomData);
        // (Its own classes are where the activity's loader says; the activity is found without one.)
        let class = (*first).find_class(c"dev/veylo/nativeapp/Trial$Child".as_ptr());
        let method = (*first).method(class, c"<init>".as_ptr(), c"()V".as_ptr());
        let activity = (*first).new_object(class, method, null());
        java.check("the activity").unwrap();
        begin(machine.cast(), (*first).new_global(activity)).unwrap();
    }
    assert_eq!(sdk(), 34);

    // From a thread Java does not know yet.
    let asked = std::thread::spawn(|| {
        with(|java| {
            let trial = java.activity()?;
            let said = java.service("clip\u{1F600}board")?;
            assert_eq!(java.read(said), "clip\u{1F600}board!");
            let twice = "dev/veylo/nativeapp/Trial.twice(IJZF)J";
            let with = [3.into(), 4_i64.into(), true.into(), 2.5_f32.into()];
            assert_eq!(java.call_static(twice, &with)?.long(), 2643);
            assert!(java.call_static(twice, &with[1..]).is_err());

            let is_it = "dev/veylo/nativeapp/Trial.isIt()Z";
            assert!(java.call(trial, is_it, &[])?.truth());
            assert!(!java.call_parent(trial, is_it, &[])?.truth());
            let half = "dev/veylo/nativeapp/Trial.half(I)F";
            assert!(
                matches!(java.call(trial, half, &[3.into()])?, Value::Float(half) if half == 1.5)
            );

            let number = "dev/veylo/nativeapp/Trial.number:I";
            java.set_number(trial, number, 8)?;
            assert_eq!(java.number(trial, number)?, 8);
            let word = "dev/veylo/nativeapp/Trial.word:Ljava/lang/String;";
            assert_eq!(
                java.part(trial, word)?
                    .map(|word| java.read(word))
                    .as_deref(),
                Some("part")
            );
            // Of something else, of nobody, and of a later Android.
            assert!(java.number(java.text("no")?, number).is_err());
            assert!(java
                .call(trial, "dev/veylo/nativeapp/Trial.nobody()V", &[])
                .is_err());
            assert!(java
                .call(trial, "35 dev/veylo/nativeapp/Trial.isIt()Z", &[])
                .is_err());
            assert!(java.class("android/content/Nobody").is_err());

            let words = [java.text("one")?, java.text("two")?];
            let words = java.list("java/lang/String", &words)?;
            let two = java.one_of(words, 1)?.map(|two| java.read(two));
            assert_eq!((java.many(words), two.as_deref()), (2, Some("two")));
            assert!(java.one_of(words, 2).is_err());
            let of = "java/util/Arrays.stream([I)Ljava/util/stream/IntStream;";
            let numbers = java.new_numbers(3)?;
            assert!(java.call_static(of, &[numbers.into()])?.object().is_some());
            assert_eq!(java.numbers(numbers), [0; 3]);
            let hash = "java/util/Arrays.hashCode([B)I";
            let hash = java.call_static(hash, &[java.bytes(&[1, 2])?.into()])?;
            assert_eq!(hash.int(), (31 + 1) * 31 + 2);
            Ok(())
        })
    });
    asked.join().unwrap().unwrap();

    let heard = Arc::new(AtomicI32::new(0));
    let count = Arc::clone(&heard);
    let ask = "dev/veylo/nativeapp/Trial.ask(Ljava/util/function/BiFunction;)Ljava/lang/Object;";
    with(|java| {
        let door = Door::new(
            java,
            &["java/util/function/BiFunction"],
            move |java, name, with| {
                let [number, word] = with else {
                    crate::bail!("other things");
                };
                let word = word.map(|word| java.read(word));
                assert_eq!((name, word.as_deref()), ("apply", Some("with")));
                count.fetch_add(1, Ordering::Relaxed);
                let more = java.plain(*number)? + 1;
                java.boxed(more.into())
            },
        )?;
        let answer = java.call_static(ask, &[door.get(java)?.into()])?;
        assert_eq!(java.plain(answer.object())?, 42);
        let same = "dev/veylo/nativeapp/Trial.same(Ljava/lang/Object;)Z";
        assert!(java.call_static(same, &[door.get(java)?.into()])?.truth());
        // One that says no, one that falls over, and one that is gone: nothing comes of any of them.
        let object = door.get(java)?;
        drop(door);
        assert!(java.call_static(ask, &[object.into()])?.object().is_none());
        for falls in [false, true] {
            let door = Door::new(
                java,
                &["java/util/function/BiFunction"],
                move |java, _, _| {
                    assert!(!falls, "(this one is meant to)");
                    java.class("android/content/Nobody").map(Some)
                },
            )?;
            assert!(java
                .call_static(ask, &[door.get(java)?.into()])?
                .object()
                .is_none());
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(heard.load(Ordering::Relaxed), 1);

    let count = Arc::clone(&heard);
    with(|java| {
        let door = Door::receiver(java, move |java, context, _| {
            let number = java.number(context, "dev/veylo/nativeapp/Trial.number:I")?;
            count.fetch_add(number, Ordering::Relaxed);
            Ok(())
        })?;
        let send = "dev/veylo/nativeapp/Trial.send(Landroid/content/BroadcastReceiver;)V";
        java.call_static(send, &[door.get(java)?.into()])?;
        Ok(())
    })
    .unwrap();
    assert_eq!(heard.load(Ordering::Relaxed), 6);
}
