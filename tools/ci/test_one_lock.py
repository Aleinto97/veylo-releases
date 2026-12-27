import unittest

from one_lock import nested


class Nested(unittest.TestCase):
    def test_a_closure_that_asks_the_context_again(self):
        text = "let a = 1;\nlet s = ctx.input(|i| {\n    i.time * f64::from(ctx.zoom_factor())\n});\n"
        self.assertEqual(list(nested(text)), [2])
        self.assertEqual(list(nested("ui.input(|i| f(ui.ctx(), i.time));")), [1])
        self.assertEqual(list(nested("ctx.data_mut(|d| keep(&ctx, d));")), [1])

    def test_one_that_does_not(self):
        text = "let zoom = ctx.zoom_factor();\nctx.input(|i| i.time * zoom);\nctx.request_repaint();"
        self.assertEqual(list(nested(text)), [])
        self.assertEqual(list(nested("d.data(id); ctx.memory(|m| m.focused())")), [])


if __name__ == "__main__":
    unittest.main()
