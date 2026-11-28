# 探针：WT 退化选区 + ExpandToEnclosingUnit(Character) 取光标格包围盒
import time

import uiautomation as auto

last = None
while True:
    try:
        c = auto.GetFocusedControl()
        pat = c.GetPattern(auto.PatternId.TextPattern)
        if not pat:
            line = f"[{c.ClassName}] 无 TextPattern"
        else:
            ranges = pat.GetSelection()
            line = f"[{c.ClassName}] 选区数={len(ranges)}"
            for r in ranges:
                rects = [str(x) for x in r.GetBoundingRectangles()]
                exp = r.Clone()
                exp.ExpandToEnclosingUnit(auto.TextUnit.Character)
                exp_rects = [str(x) for x in exp.GetBoundingRectangles()]
                exp_text = exp.GetText(10)
                line += f"\n  原始rects={rects} 扩一字符rects={exp_rects} text={exp_text!r}"
        if line != last:
            last = line
            print(line, flush=True)
    except Exception as e:
        line = f"异常: {e}"
        if line != last:
            last = line
            print(line, flush=True)
    time.sleep(0.3)
