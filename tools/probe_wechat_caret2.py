# -*- coding: utf-8 -*-
"""探针：原生 comtypes 调 ITextProvider2::GetCaretRange（uiautomation 库未实现该方法）。

对比空态/有字态 GetCaretRange 是否给出包围盒。
用法：`uv run --with comtypes python -u tools/probe_wechat_caret2.py`
"""
import time

import comtypes
import comtypes.client

comtypes.client.GetModule("UIAutomationCore.dll")
from comtypes.gen.UIAutomationClient import (  # noqa: E402
    CUIAutomation, IUIAutomation, IUIAutomationTextPattern,
    IUIAutomationTextPattern2,
)

UIA_TextPattern2Id = 10024
uia = comtypes.client.CreateObject(CUIAutomation, interface=IUIAutomation)

last = None
while True:
    try:
        el = uia.GetFocusedElement()
        cls = el.CurrentClassName
        ctype = el.GetCurrentPropertyValue(30003)  # UIA_ControlTypePropertyId
        readonly = el.GetCurrentPropertyValue(30046)  # UIA_IsReadOnlyPropertyId
        line = f"[{cls}] ControlType={ctype} IsReadOnly={readonly}"
        p1 = el.GetCurrentPattern(10014)  # UIA_TextPatternId（10022 是 ScrollItem，勿再用错）
        if p1:
            pat1 = p1.QueryInterface(IUIAutomationTextPattern)
            doc = pat1.DocumentRange.GetText(50)
            sels = []
            sel_arr = pat1.GetSelection()
            for i in range(sel_arr.Length):
                r = sel_arr.GetElement(i)
                exp = r.Clone()
                exp.ExpandToEnclosingUnit(0)
                fwd = r.Clone()
                moved = fwd.Move(0, 1)  # Character+1：0=已在文档末尾
                rects = list(r.GetBoundingRectangles())           # 原始 rect
                exp_rects = list(exp.GetBoundingRectangles())     # 扩格 rect
                cell = exp.GetText(10)                            # 扩到的字符格内容
                if rects:
                    pos = f"原始右缘→{rects[0] + rects[2]}"
                elif exp_rects:
                    # 候选规则：扩到的格子有字且光标在文档末尾 → 取右缘，否则左缘
                    edge = "右" if (cell and moved == 0) else "左"
                    pos = f"规则取{edge}缘→{exp_rects[0] + (exp_rects[2] if edge == '右' else 0)}"
                else:
                    pos = "无 rect"
                sels.append((rects, exp_rects, cell, moved, pos))
            line += f" 选区={sels} 全文={doc!r}"
        p = el.GetCurrentPattern(UIA_TextPattern2Id)
        if not p:
            line += " 无 TextPattern2"
        else:
            pat = p.QueryInterface(IUIAutomationTextPattern2)
            active, rng = pat.GetCaretRange()
            rects = rng.GetBoundingRectangles()
            exp = rng.Clone()
            exp.ExpandToEnclosingUnit(0)  # Character
            exp_rects = exp.GetBoundingRectangles()
            line += f" | caret2原始={list(rects)} 扩格={list(exp_rects)} active={active}"
        if line != last:
            last = line
            print(f"[{time.strftime('%H:%M:%S')}]{line}", flush=True)
    except Exception as e:
        line = f"异常: {e!r}"
        if line != last:
            last = line
            print(f"[{time.strftime('%H:%M:%S')}]{line}", flush=True)
    time.sleep(0.3)
