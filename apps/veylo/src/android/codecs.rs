//! The video decoders Android has (`MediaCodecList`): what each takes, by its own word.

use veylo_base::error::{Context, Result};
use veylo_base::java::{self, sdk, Java, Object, Value};
use veylo_player::decoders::{self, AndroidDecoder};

type Error = veylo_base::error::Error;

/// Goes through all of them, with each kind of video one takes: its name, the kind, the decoder and what it says of
/// that. One that does not answer is left out; without a list nothing is known.
fn each(
    mut look: impl FnMut(Java<'_>, &str, &str, Object<'_>, Object<'_>) -> Result<()>,
) -> Result<()> {
    java::with(|java| {
        // `REGULAR_CODECS`
        let all = java.make("android/media/MediaCodecList.<init>(I)V", &[0.into()])?;
        let list = "android/media/MediaCodecList.getCodecInfos()[Landroid/media/MediaCodecInfo;";
        let list = java.call(all, list, &[])?.object().context("no list")?;
        for at in 0..java.many(list) {
            // (In a frame of its own: there may be a hundred, and Java keeps what a frame was given.)
            let one = java::with(|java| {
                let one = java.one_of(list, at)?.context("no decoder")?;
                let is = "android/media/MediaCodecInfo.isEncoder()Z";
                if java.call(one, is, &[])?.truth() {
                    return Ok(());
                }
                let name = "android/media/MediaCodecInfo.getName()Ljava/lang/String;";
                let name = java.read_value(java.call(one, name, &[])?);
                let name = name.context("no name")?;
                let kinds = "android/media/MediaCodecInfo.getSupportedTypes()[Ljava/lang/String;";
                let kinds = java.call(one, kinds, &[])?.object().context("no kinds")?;
                for at in 0..java.many(kinds) {
                    let Some(kind) = java.one_of(kinds, at)? else {
                        continue;
                    };
                    let said = java.read(kind);
                    if !said.to_ascii_lowercase().starts_with("video/") {
                        continue;
                    }
                    let takes = "android/media/MediaCodecInfo.getCapabilitiesForType(\
                                 Ljava/lang/String;)\
                                 Landroid/media/MediaCodecInfo$CodecCapabilities;";
                    let looked = java
                        .call(one, takes, &[kind.into()])
                        .and_then(|takes| takes.object().context("nothing said of it"))
                        .and_then(|takes| look(java, &name, &said, one, takes));
                    if let Err(why) = looked {
                        eprintln!("{name}, {said}: {why:#}");
                    }
                }
                Ok(())
            });
            if let Err(why) = one {
                eprintln!("A decoder of Android's: {why:#}");
            }
        }
        Ok(())
    })
}
/// The profiles it takes, each with the highest level.
fn profiles(java: Java<'_>, takes: Object<'_>) -> Result<Vec<(i32, i32)>> {
    let list = "android/media/MediaCodecInfo$CodecCapabilities.profileLevels:\
                [Landroid/media/MediaCodecInfo$CodecProfileLevel;";
    let Some(list) = java.part(takes, list)? else {
        return Ok(Vec::new());
    };
    let all = (0..java.many(list)).map(|at| {
        // (Some list hundreds.)
        java::with(|java| {
            let one = java.one_of(list, at)?.context("no profile")?;
            let profile = "android/media/MediaCodecInfo$CodecProfileLevel.profile:I";
            let level = "android/media/MediaCodecInfo$CodecProfileLevel.level:I";
            Ok((java.number(one, profile)?, java.number(one, level)?))
        })
    });
    all.collect()
}

/// Those that take Dolby Vision, but for the ones that show their pictures to nobody: by name, with their profiles.
pub fn dolby_vision() -> Vec<(String, Vec<(i32, i32)>)> {
    let mut found = Vec::new();
    let looked = each(|java, name, kind, _, takes| {
        if kind.eq_ignore_ascii_case("video/dolby-vision") && !name.ends_with(".secure") {
            found.push((name.to_owned(), profiles(java, takes)?));
        }
        Ok(())
    });
    if let Err(why) = looked {
        eprintln!("The decoders of Dolby Vision: {why:#}");
    }
    found
}

/// All of them, for Play's choice of a source: `None` where Android could not be asked.
pub fn all() -> Option<Vec<AndroidDecoder>> {
    let mut found = Vec::new();
    let looked = each(|java, name, kind, one, takes| {
        let hardware = if sdk() >= 29 {
            let is = "29 android/media/MediaCodecInfo.isHardwareAccelerated()Z";
            let not = "29 android/media/MediaCodecInfo.isSoftwareOnly()Z";
            java.call(one, is, &[])?.truth() && !java.call(one, not, &[])?.truth()
        } else {
            decoders::is_hardware_by_name(name)
        };
        let profiles: Vec<i32> = profiles(java, takes)?.into_iter().map(|(p, _)| p).collect();
        let video = "android/media/MediaCodecInfo$CodecCapabilities.getVideoCapabilities()\
                     Landroid/media/MediaCodecInfo$VideoCapabilities;";
        let video = java.call(takes, video, &[])?.object();
        let most = |line| {
            let Some(video) = video else {
                return Ok::<_, Error>(0);
            };
            let range = java.call(video, line, &[])?.object().context("no sizes")?;
            let most = "android/util/Range.getUpper()Ljava/lang/Comparable;";
            let most = java.call(range, most, &[]).map(Value::object)?;
            Ok(u32::try_from(java.plain(most)?).unwrap_or(0))
        };
        found.push(AndroidDecoder {
            name: name.to_owned(),
            mime: kind.to_owned(),
            hardware,
            supports_10bit: decoders::takes_ten_bits(kind, &profiles),
            max_width: most(
                "android/media/MediaCodecInfo$VideoCapabilities.getSupportedWidths()\
                 Landroid/util/Range;",
            )?,
            max_height: most(
                "android/media/MediaCodecInfo$VideoCapabilities.getSupportedHeights()\
                 Landroid/util/Range;",
            )?,
        });
        Ok(())
    });
    match looked {
        Ok(()) => Some(found),
        Err(why) => {
            eprintln!("The decoders of Android: {why:#}");
            None
        }
    }
}
