use super::{CallingConvention, Contract, Layout, Parameter, ReturnType, Signature};

contracts! {
    Gdi32 prototypes {
        BitBlt => signature!(Stdcall, Win32Bool, 9; Pointer(hdc), Dword(x), Dword(y), Dword(cx), Dword(cy), Pointer(hdc_src), Dword(x1), Dword(y1), Dword(rop)),
        CombineRgn => signature!(Stdcall, Generic, 4; Pointer(hrgn_dst), Pointer(hrgn_src1), Pointer(hrgn_src2), Dword(i_mode)),
        CreateBrushIndirect => signature!(Stdcall, Generic, 1; Pointer(plbrush)),
        CreateDIBSection => signature!(Stdcall, Generic, 6; Pointer(hdc), Pointer(pbmi), Dword(usage), Pointer(ppv_bits), Pointer(h_section), Dword(offset)),
        CreateFontA => signature!(Stdcall, Generic, 14; Dword(c_height), Dword(c_width), Dword(c_escapement), Dword(c_orientation), Dword(c_weight), Dword(b_italic), Dword(b_underline), Dword(b_strike_out), Dword(i_char_set), Dword(i_out_precision), Dword(i_clip_precision), Dword(i_quality), Dword(i_pitch_and_family), AnsiString(psz_face_name)),
        CreateFontIndirectA | CreateFontIndirectW => signature!(Stdcall, Generic, 1; Pointer(lplf)),
        CreateFontW => signature!(Stdcall, Generic, 14; Dword(c_height), Dword(c_width), Dword(c_escapement), Dword(c_orientation), Dword(c_weight), Dword(b_italic), Dword(b_underline), Dword(b_strike_out), Dword(i_char_set), Dword(i_out_precision), Dword(i_clip_precision), Dword(i_quality), Dword(i_pitch_and_family), WideString(psz_face_name)),
        CreatePatternBrush => signature!(Stdcall, Generic, 1; Pointer(hbm)),
        CreatePalette => signature!(Stdcall, Handle, 1; Pointer(palette)),
        CreatePenIndirect => signature!(Stdcall, Generic, 1; Pointer(plpen)),
        CreateRectRgn => signature!(Stdcall, Generic, 4; Dword(x1), Dword(y1), Dword(x2), Dword(y2)),
        CreateRectRgnIndirect => signature!(Stdcall, Generic, 1; Pointer(lprect)),
        EndDoc | EndPage | GetLayout | GetMapMode | GetPolyFillMode | GetROP2 | GetStretchBltMode
        | GetTextAlign | StartPage => signature!(Stdcall, Generic, 1; Pointer(hdc)),
        EnumFontFamiliesExA | EnumFontFamiliesExW => signature!(Stdcall, Generic, 5; Pointer(hdc), Pointer(lp_logfont), Pointer(lp_proc), Pointer(l_param), Dword(dw_flags)),
        ExcludeClipRect | IntersectClipRect => signature!(Stdcall, Generic, 5; Pointer(hdc), Dword(left), Dword(top), Dword(right), Dword(bottom)),
        ExtTextOutA | ExtTextOutW => signature!(Stdcall, Generic, 8; Pointer(hdc), Dword(x), Dword(y), Dword(options), Pointer(lprect), Pointer(lp_string), Dword(c), Pointer(lp_dx)),
        GetDIBColorTable => signature!(Stdcall, Generic, 4; Pointer(hdc), Dword(i_start), Dword(c_entries), Pointer(prgbq)),
        GetDIBits => signature!(Stdcall, Generic, 7; Pointer(hdc), Pointer(hbm), Dword(start), Dword(c_lines), Pointer(lpv_bits), Pointer(lpbmi), Dword(usage)),
        GetSystemPaletteEntries => signature!(Stdcall, Generic, 4; Pointer(hdc), Dword(i_start), Dword(c_entries), Pointer(p_pal_entries)),
        TextOutA | TextOutW => signature!(Stdcall, Win32Bool, 5; Pointer(hdc), Dword(x), Dword(y), Pointer(text), Dword(count)),
        GetPixel => signature!(Stdcall, Generic, 3; Pointer(hdc), Dword(x), Dword(y)),
        LineTo => signature!(Stdcall, Win32Bool, 3; Pointer(hdc), Dword(x), Dword(y)),
        MoveToEx => signature!(Stdcall, Generic, 4; Pointer(hdc), Dword(x), Dword(y), Pointer(lppt)),
        PatBlt => signature!(Stdcall, Generic, 6; Pointer(hdc), Dword(x), Dword(y), Dword(w), Dword(h), Dword(rop)),
        RemoveFontResourceExA => signature!(Stdcall, Generic, 3; AnsiString(name), Dword(fl), Pointer(pdv)),
        RemoveFontResourceExW => signature!(Stdcall, Generic, 3; WideString(name), Dword(fl), Pointer(pdv)),
        SelectClipRgn => signature!(Stdcall, Generic, 2; Pointer(hdc), Pointer(hrgn)),
        SetDIBits => signature!(Stdcall, Generic, 7; Pointer(hdc), Pointer(hbm), Dword(start), Dword(c_lines), Pointer(lp_bits), Pointer(lpbmi), Dword(color_use)),
        SetPixel => signature!(Stdcall, Generic, 4; Pointer(hdc), Dword(x), Dword(y), Dword(color)),
        StretchBlt => signature!(Stdcall, Generic, 11; Pointer(hdc_dest), Dword(x_dest), Dword(y_dest), Dword(w_dest), Dword(h_dest), Pointer(hdc_src), Dword(x_src), Dword(y_src), Dword(w_src), Dword(h_src), Dword(rop)),
        AddFontResourceExA => signature!(Stdcall, Generic, 3; AnsiString(name), Dword(flags), Pointer(reserved)),
        AddFontResourceExW => signature!(Stdcall, Generic, 3; WideString(name), Dword(flags), Pointer(reserved)),
        StartDocA => signature!(Stdcall, Generic, 2; Pointer(dc), Pointer(doc_info)),
        StartDocW => signature!(Stdcall, Generic, 2; Pointer(dc), Pointer(doc_info)),
        Polygon => signature!(Stdcall, Win32Bool, 3; Pointer(dc), Pointer(points), Dword(count)),
        SelectObject => signature!(Stdcall, Generic, 2; Pointer(dc), Pointer(object)),
        Arc => signature!(Stdcall, Win32Bool, 9; Pointer(dc), Dword(left), Dword(top), Dword(right), Dword(bottom), Dword(start_x), Dword(start_y), Dword(end_x), Dword(end_y)),
        Chord => signature!(Stdcall, Win32Bool, 9; Pointer(dc), Dword(left), Dword(top), Dword(right), Dword(bottom), Dword(start_x), Dword(start_y), Dword(end_x), Dword(end_y)),
        Pie => signature!(Stdcall, Win32Bool, 9; Pointer(dc), Dword(left), Dword(top), Dword(right), Dword(bottom), Dword(start_x), Dword(start_y), Dword(end_x), Dword(end_y)),
        Ellipse => signature!(Stdcall, Win32Bool, 5; Pointer(dc), Dword(left), Dword(top), Dword(right), Dword(bottom)),
        Rectangle => signature!(Stdcall, Win32Bool, 5; Pointer(dc), Dword(left), Dword(top), Dword(right), Dword(bottom)),
        Polyline => signature!(Stdcall, Win32Bool, 3; Pointer(dc), Pointer(points), Dword(count)),
        PolyBezier => signature!(Stdcall, Win32Bool, 3; Pointer(dc), Pointer(points), Dword(count)),
        GetCharWidth32A => signature!(Stdcall, Win32Bool, 4; Pointer(dc), Dword(first_char), Dword(last_char), Pointer(widths)),
        GetCharWidth32W => signature!(Stdcall, Win32Bool, 4; Pointer(dc), Dword(first_char), Dword(last_char), Pointer(widths)),
        GetCharABCWidthsFloatA | GetCharABCWidthsFloatW => signature!(Stdcall, Win32Bool, 4; Pointer(dc), Dword(first_char), Dword(last_char), Pointer(widths)),
        GetCharABCWidthsI | GetCharWidthI => signature!(Stdcall, Win32Bool, 5; Pointer(dc), Dword(first_glyph), Dword(count), Pointer(indices), Pointer(widths)),
        GetCharABCWidthsA => signature!(Stdcall, Win32Bool, 4; Pointer(dc), Dword(first_char), Dword(last_char), Pointer(widths)),
        GetCharABCWidthsW => signature!(Stdcall, Win32Bool, 4; Pointer(dc), Dword(first_char), Dword(last_char), Pointer(widths)),
        GetTextExtentPoint32A => signature!(Stdcall, Win32Bool, 4; Pointer(dc), Pointer(text), Dword(count), Pointer(size)),
        GetTextExtentPoint32W => signature!(Stdcall, Win32Bool, 4; Pointer(dc), Pointer(text), Dword(count), Pointer(size)),
        GetTextMetricsA => signature!(Stdcall, Win32Bool, 2; Pointer(dc), Pointer(metrics)),
        GetTextMetricsW => signature!(Stdcall, Win32Bool, 2; Pointer(dc), Pointer(metrics)),
    } frames {
        CreateCompatibleDC | CreateSolidBrush | DeleteDC | DeleteObject | GetBkColor | GetBkMode
        | GetDCBrushColor | GetDCPenColor | GetObjectType | GetStockObject | GetTextColor
        | SaveDC => Layout::stdcall(1),
        CreateHatchBrush | GetClipBox | GetCurrentObject | GetDeviceCaps | GetNearestColor
        | GetWorldTransform | RestoreDC | SetBkColor | SetBkMode | SetDCBrushColor
        | SetDCPenColor | SetLayout | SetMapMode | SetPolyFillMode | SetROP2 | SetStretchBltMode
        | SetTextAlign | SetTextColor | SetWorldTransform => Layout::stdcall(2),
        CreateCompatibleBitmap | CreatePen | GetObjectA | GetObjectW | GetTextFaceA
        | GetTextFaceW => Layout::stdcall(3),
        CreateDCA | CreateDCW | SetViewportOrgEx | SetWindowOrgEx => Layout::stdcall(4),
    }
}
