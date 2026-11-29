import 'dart:math' as math;

import 'package:flutter/widgets.dart';
import 'package:flutter_svg/flutter_svg.dart';

import 'veylo_focus.dart';

class GoogleSignInButton extends StatelessWidget {
  const GoogleSignInButton({
    super.key,
    required this.label,
    required this.onTap,
  });

  final String label;
  final VoidCallback? onTap;

  // Google Identity's Android/Web light button mark. Flutter supplies the
  // angular gradient because the supplied SVG uses an HTML conic-gradient.
  static const _mark =
      '<svg xmlns="http://www.w3.org/2000/svg" viewBox="10 10 20 20">'
      '<path d="M29.3987 18.1814H19.9849V22.0445H25.3598C25.1286 23.294 24.4294 24.3596 23.3676 25.0712C22.4746 25.6716 '
      '21.3266 26.0211 19.9849 26.0211C17.3864 26.0211 15.1823 24.2666 14.3947 21.9004C14.1952 21.2989 14.0853 '
      '20.6599 14.0853 19.9983C14.0853 19.3367 14.1952 18.6966 14.3947 18.0962C15.1823 15.7311 17.3864 13.9755 '
      '19.9849 13.9755C21.4524 13.9755 22.767 14.4816 23.8039 15.4713L26.6653 12.6057C24.936 10.9908 22.6786 10 '
      '19.9849 10C16.0832 10 12.705 12.2414 11.0618 15.5076C10.383 16.8592 10 18.3834 10 19.9994C10 21.6155 10.383 '
      '23.1396 11.0618 24.4913C12.705 27.7597 16.0832 30 19.9849 30C22.6797 30 24.9485 29.1137 26.6018 '
      '27.5861C28.4887 25.8452 29.5732 23.2702 29.5732 20.2275C29.5732 19.5182 29.5131 18.835 29.3987 '
      '18.1825V18.1814Z"/>'
      '</svg>';

  @override
  Widget build(BuildContext context) => Semantics(
    button: true,
    enabled: onTap != null,
    child: VeyloFocus(
      radius: 20,
      onActivate: onTap,
      child: MouseRegion(
        cursor: onTap != null
            ? SystemMouseCursors.click
            : SystemMouseCursors.basic,
        child: GestureDetector(
          onTap: onTap,
          child: Container(
            constraints: const BoxConstraints(minHeight: 40),
            padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
            decoration: BoxDecoration(
              color: const Color(0xFFFFFFFF),
              border: Border.all(color: const Color(0xFF747775)),
              borderRadius: BorderRadius.circular(20),
            ),
            child: Row(
              mainAxisSize: MainAxisSize.min,
              children: [
                SizedBox.square(
                  dimension: 20,
                  child: ShaderMask(
                    blendMode: BlendMode.srcIn,
                    shaderCallback: (bounds) => const SweepGradient(
                      center: Alignment(-0.032, -0.021),
                      transform: GradientRotation(-math.pi / 4),
                      stops: [
                        0,
                        0.012,
                        0.109,
                        0.200,
                        0.269,
                        0.336,
                        0.430,
                        0.498,
                        0.566,
                        0.630,
                        0.699,
                        0.759,
                        0.804,
                        1,
                      ],
                      colors: [
                        Color(0xFFFF4641),
                        Color(0xFFFF4641),
                        Color(0xFF3186FF),
                        Color(0xFF3186FF),
                        Color(0xFF00A5B7),
                        Color(0xFF0EBC5F),
                        Color(0xFF0EBC5F),
                        Color(0xFF6CC400),
                        Color(0xFFFFCC00),
                        Color(0xFFFFD314),
                        Color(0xFFFFCC00),
                        Color(0xFFFF6A2B),
                        Color(0xFFFD4641),
                        Color(0xFFFF4641),
                      ],
                    ).createShader(bounds),
                    child: SvgPicture.string(_mark),
                  ),
                ),
                const SizedBox(width: 10),
                Flexible(
                  child: Text(
                    label,
                    style: const TextStyle(
                      color: Color(0xFF1F1F1F),
                      fontFamily: 'Google Sans',
                      fontFamilyFallback: ['Roboto', 'Arial'],
                      fontSize: 14,
                      height: 20 / 14,
                      fontWeight: FontWeight.w500,
                    ),
                  ),
                ),
              ],
            ),
          ),
        ),
      ),
    ),
  );
}
