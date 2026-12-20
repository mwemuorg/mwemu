use super::{CallingConvention, Contract, Layout, Parameter, ReturnType, Signature};

contracts! {
    OleAut32 prototypes {
        BSTR_UserFree | BSTR_UserFree64 | HWND_UserFree | HWND_UserFree64 | LPSAFEARRAY_UserFree
        | LPSAFEARRAY_UserFree64 | VARIANT_UserFree | VARIANT_UserFree64 => signature!(Stdcall, Void, 2; Pointer(flags), Pointer(object)),
        BSTR_UserMarshal | BSTR_UserMarshal64 | BSTR_UserUnmarshal | BSTR_UserUnmarshal64
        | HWND_UserMarshal | HWND_UserMarshal64 | HWND_UserUnmarshal | HWND_UserUnmarshal64
        | LPSAFEARRAY_UserMarshal | LPSAFEARRAY_UserMarshal64 | LPSAFEARRAY_UserUnmarshal
        | LPSAFEARRAY_UserUnmarshal64 | VARIANT_UserMarshal | VARIANT_UserMarshal64
        | VARIANT_UserUnmarshal | VARIANT_UserUnmarshal64 => signature!(Stdcall, Generic, 3; Pointer(flags), Pointer(buffer), Pointer(object)),
        BSTR_UserSize | BSTR_UserSize64 | HWND_UserSize | HWND_UserSize64 | LPSAFEARRAY_UserSize
        | LPSAFEARRAY_UserSize64 | VARIANT_UserSize | VARIANT_UserSize64 => signature!(Stdcall, Generic, 3; Pointer(flags), Dword(starting_offset), Pointer(object)),
        ClearCustData => signature!(Stdcall, Void, 1; Pointer(p_cust_data)),
        CreateDispTypeInfo => signature!(Stdcall, Hresult, 3; Pointer(pidata), Dword(lcid), Pointer(pptinfo)),
        CreateErrorInfo => signature!(Stdcall, Hresult, 1; Pointer(pperrinfo)),
        CreateStdDispatch => signature!(Stdcall, Hresult, 4; Pointer(punk_outer), Pointer(pv_this), Pointer(ptinfo), Pointer(ppunk_std_disp)),
        CreateTypeLib | CreateTypeLib2 => signature!(Stdcall, Hresult, 3; Dword(syskind), Pointer(sz_file), Pointer(ppctlib)),
        DispInvoke => signature!(Stdcall, Hresult, 8; Pointer(this), Pointer(ptinfo), Dword(dispid_member), Word(w_flags), Pointer(pparams), Pointer(pvar_result), Pointer(pexcepinfo), Pointer(pu_arg_err)),
        DosDateTimeToVariantTime => signature!(Stdcall, Generic, 3; Word(w_dos_date), Word(w_dos_time), Pointer(pvtime)),
        GetActiveObject => signature!(Stdcall, Hresult, 3; Pointer(rclsid), Pointer(pv_reserved), Pointer(ppunk)),
        GetErrorInfo => signature!(Stdcall, Hresult, 2; Dword(dw_reserved), Pointer(pperrinfo)),
        LHashValOfNameSys | LHashValOfNameSysA => signature!(Stdcall, Generic, 3; Dword(syskind), Dword(lcid), Pointer(sz_name)),
        LoadRegTypeLib => signature!(Stdcall, Hresult, 5; Pointer(rguid), Word(w_ver_major), Word(w_ver_minor), Dword(lcid), Pointer(pptlib)),
        LoadTypeLib => signature!(Stdcall, Hresult, 2; WideString(sz_file), Pointer(pptlib)),
        LoadTypeLibEx => signature!(Stdcall, Hresult, 3; Pointer(sz_file), Dword(regkind), Pointer(pptlib)),
        OaBuildVersion => signature!(Stdcall, Generic, 0; ),
        OaEnablePerUserTLibRegistration => signature!(Stdcall, Void, 0; ),
        OleCreatePropertyFrame => signature!(Stdcall, Hresult, 11; Pointer(hwnd_owner), Dword(x), Dword(y), Pointer(lpsz_caption), Dword(c_objects), Pointer(pp_unk), Dword(c_pages), Pointer(p_page_cls_id), Dword(lcid), Dword(dw_reserved), Pointer(pv_reserved)),
        OleCreatePropertyFrameIndirect => signature!(Stdcall, Hresult, 1; Pointer(lp_params)),
        OleIconToCursor => signature!(Stdcall, Generic, 2; Pointer(hinst_exe), Pointer(h_icon)),
        OleSavePictureFile => signature!(Stdcall, Hresult, 2),
        RegisterTypeLib | RegisterTypeLibForUser => signature!(Stdcall, Hresult, 3; Pointer(ptlib), WideString(sz_full_path), WideString(sz_help_dir)),
        SafeArrayAccessData => signature!(Stdcall, Hresult, 2; Pointer(psa), Pointer(ppv_data)),
        SafeArrayAllocData | SafeArrayDestroy | SafeArrayDestroyData | SafeArrayDestroyDescriptor
        | SafeArrayLock | SafeArrayUnaccessData | SafeArrayUnlock => signature!(Stdcall, Hresult, 1; Pointer(psa)),
        SafeArrayAllocDescriptor => signature!(Stdcall, Hresult, 2; Dword(c_dims), Pointer(ppsa_out)),
        SafeArrayAllocDescriptorEx => signature!(Stdcall, Hresult, 3; Word(vt), Dword(c_dims), Pointer(ppsa_out)),
        SafeArrayCopy => signature!(Stdcall, Hresult, 2; Pointer(psa), Pointer(ppsa_out)),
        SafeArrayCopyData => signature!(Stdcall, Hresult, 2; Pointer(psa_source), Pointer(psa_target)),
        SafeArrayCreate => signature!(Stdcall, Generic, 3; Word(vt), Dword(c_dims), Pointer(rgsabound)),
        SafeArrayCreateEx => signature!(Stdcall, Generic, 4; Word(vt), Dword(c_dims), Pointer(rgsabound), Pointer(pv_extra)),
        SafeArrayCreateVector => signature!(Stdcall, Generic, 3; Word(vt), Dword(l_lbound), Dword(c_elements)),
        SafeArrayCreateVectorEx => signature!(Stdcall, Generic, 4; Word(vt), Dword(l_lbound), Dword(c_elements), Pointer(pv_extra)),
        SafeArrayGetDim | SafeArrayGetElemsize => signature!(Stdcall, Generic, 1; Pointer(psa)),
        SafeArrayGetElement | SafeArrayPutElement => signature!(Stdcall, Hresult, 3; Pointer(psa), Pointer(rg_indices), Pointer(pv)),
        SafeArrayGetIID => signature!(Stdcall, Hresult, 2; Pointer(psa), Pointer(pguid)),
        SafeArrayGetLBound => signature!(Stdcall, Hresult, 3; Pointer(psa), Dword(n_dim), Pointer(pl_lbound)),
        SafeArrayGetRecordInfo | SafeArraySetRecordInfo => signature!(Stdcall, Hresult, 2; Pointer(psa), Pointer(prinfo)),
        SafeArrayGetUBound => signature!(Stdcall, Hresult, 3; Pointer(psa), Dword(n_dim), Pointer(pl_ubound)),
        SafeArrayGetVartype => signature!(Stdcall, Hresult, 2; Pointer(psa), Pointer(pvt)),
        SafeArrayPtrOfIndex => signature!(Stdcall, Hresult, 3; Pointer(psa), Pointer(rg_indices), Pointer(ppv_data)),
        SafeArrayReleaseData => signature!(Stdcall, Void, 1; Pointer(p_data)),
        SafeArrayReleaseDescriptor => signature!(Stdcall, Void, 1; Pointer(psa)),
        SafeArraySetIID => signature!(Stdcall, Hresult, 2; Pointer(psa), Pointer(guid)),
        SetErrorInfo => signature!(Stdcall, Hresult, 2; Dword(dw_reserved), Pointer(perrinfo)),
        SysAddRefString => signature!(Stdcall, Hresult, 1),
        SysReleaseString => signature!(Stdcall, Void, 1),
        SystemTimeToVariantTime => signature!(Stdcall, Generic, 2; Pointer(lp_system_time), Pointer(pvtime)),
        UnRegisterTypeLib => signature!(Stdcall, Hresult, 5; Pointer(lib_id), Word(w_ver_major), Word(w_ver_minor), Dword(lcid), Dword(syskind)),
        UnRegisterTypeLibForUser => signature!(Stdcall, Hresult, 5; Pointer(lib_id), Word(w_major_ver_num), Word(w_minor_ver_num), Dword(lcid), Dword(syskind)),
        VarBoolFromCy | VarDecFromCy | VarI1FromCy | VarI2FromCy | VarI4FromCy | VarI8FromCy
        | VarR4FromCy | VarR8FromCy | VarUI1FromCy | VarUI2FromCy | VarUI4FromCy | VarUI8FromCy => signature!(Stdcall, Hresult, 2, words = 3),
        VarBoolFromDec => signature!(Stdcall, Hresult, 2; Pointer(pdec_in), Pointer(pbool_out)),
        VarBoolFromDisp => signature!(Stdcall, Hresult, 3; Pointer(pdisp_in), Dword(lcid), Pointer(pbool_out)),
        VarBoolFromStr => signature!(Stdcall, Hresult, 4; WideString(str_in), Dword(lcid), Dword(dw_flags), Pointer(pbool_out)),
        VarBstrCmp => signature!(Stdcall, Hresult, 4),
        VarBstrFromBool => signature!(Stdcall, Hresult, 4; Word(bool_in), Dword(lcid), Dword(dw_flags), Pointer(pbstr_out)),
        VarBstrFromCy => signature!(Stdcall, Hresult, 4, words = 5),
        VarBstrFromDec => signature!(Stdcall, Hresult, 4; Pointer(pdec_in), Dword(lcid), Dword(dw_flags), Pointer(pbstr_out)),
        VarBstrFromDisp => signature!(Stdcall, Hresult, 4; Pointer(pdisp_in), Dword(lcid), Dword(dw_flags), Pointer(pbstr_out)),
        VarBstrFromI1 => signature!(Stdcall, Hresult, 4; Byte(c_in), Dword(lcid), Dword(dw_flags), Pointer(pbstr_out)),
        VarBstrFromI2 => signature!(Stdcall, Hresult, 4; Word(i_val), Dword(lcid), Dword(dw_flags), Pointer(pbstr_out)),
        VarBstrFromI4 => signature!(Stdcall, Hresult, 4; Dword(l_in), Dword(lcid), Dword(dw_flags), Pointer(pbstr_out)),
        VarBstrFromI8 => signature!(Stdcall, Hresult, 4, words = 5; Qword(i64_in), Dword(lcid), Dword(dw_flags), Pointer(pbstr_out)),
        VarBstrFromUI1 => signature!(Stdcall, Hresult, 4; Byte(b_val), Dword(lcid), Dword(dw_flags), Pointer(pbstr_out)),
        VarBstrFromUI2 => signature!(Stdcall, Hresult, 4; Word(ui_in), Dword(lcid), Dword(dw_flags), Pointer(pbstr_out)),
        VarBstrFromUI4 => signature!(Stdcall, Hresult, 4; Dword(ul_in), Dword(lcid), Dword(dw_flags), Pointer(pbstr_out)),
        VarBstrFromUI8 => signature!(Stdcall, Hresult, 4, words = 5; Qword(ui64_in), Dword(lcid), Dword(dw_flags), Pointer(pbstr_out)),
        VarCmp => signature!(Stdcall, Generic, 4; Pointer(pvar_left), Pointer(pvar_right), Dword(lcid), Dword(dw_flags)),
        VarCyCmp => signature!(Stdcall, Generic, 2, words = 4),
        VarDecCmp => signature!(Stdcall, Generic, 2; Pointer(pdec_left), Pointer(pdec_right)),
        VarDecFromDisp => signature!(Stdcall, Hresult, 3; Pointer(pdisp_in), Dword(lcid), Pointer(pdec_out)),
        VarDecFromStr => signature!(Stdcall, Hresult, 4; WideString(str_in), Dword(lcid), Dword(dw_flags), Pointer(pdec_out)),
        VarI1FromDec => signature!(Stdcall, Hresult, 2; Pointer(pdec_in), Pointer(pc_out)),
        VarI1FromDisp => signature!(Stdcall, Hresult, 3; Pointer(pdisp_in), Dword(lcid), Pointer(pc_out)),
        VarI1FromStr => signature!(Stdcall, Hresult, 4; WideString(str_in), Dword(lcid), Dword(dw_flags), Pointer(pc_out)),
        VarI2FromDec => signature!(Stdcall, Hresult, 2; Pointer(pdec_in), Pointer(ps_out)),
        VarI2FromDisp => signature!(Stdcall, Hresult, 3; Pointer(pdisp_in), Dword(lcid), Pointer(ps_out)),
        VarI2FromStr => signature!(Stdcall, Hresult, 4; WideString(str_in), Dword(lcid), Dword(dw_flags), Pointer(ps_out)),
        VarI4FromDec => signature!(Stdcall, Hresult, 2; Pointer(pdec_in), Pointer(pl_out)),
        VarI4FromDisp => signature!(Stdcall, Hresult, 3; Pointer(pdisp_in), Dword(lcid), Pointer(pl_out)),
        VarI4FromStr => signature!(Stdcall, Hresult, 4; WideString(str_in), Dword(lcid), Dword(dw_flags), Pointer(pl_out)),
        VarI8FromDec | VarUI8FromDec => signature!(Stdcall, Hresult, 2; Pointer(pdec_in), Pointer(pi64_out)),
        VarI8FromDisp | VarUI8FromDisp => signature!(Stdcall, Hresult, 3; Pointer(pdisp_in), Dword(lcid), Pointer(pi64_out)),
        VarI8FromStr | VarUI8FromStr => signature!(Stdcall, Hresult, 4; WideString(str_in), Dword(lcid), Dword(dw_flags), Pointer(pi64_out)),
        VarR4FromDec => signature!(Stdcall, Hresult, 2; Pointer(pdec_in), Pointer(pflt_out)),
        VarR4FromDisp => signature!(Stdcall, Hresult, 3; Pointer(pdisp_in), Dword(lcid), Pointer(pflt_out)),
        VarR4FromStr => signature!(Stdcall, Hresult, 4; WideString(str_in), Dword(lcid), Dword(dw_flags), Pointer(pflt_out)),
        VarR8FromDec => signature!(Stdcall, Hresult, 2; Pointer(pdec_in), Pointer(pdbl_out)),
        VarR8FromDisp => signature!(Stdcall, Hresult, 3; Pointer(pdisp_in), Dword(lcid), Pointer(pdbl_out)),
        VarR8FromStr => signature!(Stdcall, Hresult, 4; WideString(str_in), Dword(lcid), Dword(dw_flags), Pointer(pdbl_out)),
        VarUI1FromDec => signature!(Stdcall, Hresult, 2; Pointer(pdec_in), Pointer(pb_out)),
        VarUI1FromDisp => signature!(Stdcall, Hresult, 3; Pointer(pdisp_in), Dword(lcid), Pointer(pb_out)),
        VarUI1FromStr => signature!(Stdcall, Hresult, 4; WideString(str_in), Dword(lcid), Dword(dw_flags), Pointer(pb_out)),
        VarUI2FromDec => signature!(Stdcall, Hresult, 2; Pointer(pdec_in), Pointer(pui_out)),
        VarUI2FromDisp => signature!(Stdcall, Hresult, 3; Pointer(pdisp_in), Dword(lcid), Pointer(pui_out)),
        VarUI2FromStr => signature!(Stdcall, Hresult, 4; WideString(str_in), Dword(lcid), Dword(dw_flags), Pointer(pui_out)),
        VarUI4FromDec => signature!(Stdcall, Hresult, 2; Pointer(pdec_in), Pointer(pul_out)),
        VarUI4FromDisp => signature!(Stdcall, Hresult, 3; Pointer(pdisp_in), Dword(lcid), Pointer(pul_out)),
        VarUI4FromStr => signature!(Stdcall, Hresult, 4; WideString(str_in), Dword(lcid), Dword(dw_flags), Pointer(pul_out)),
        VariantChangeType => signature!(Stdcall, Hresult, 4; Pointer(pvarg_dest), Pointer(pvar_src), Word(w_flags), Word(vt)),
        VariantChangeTypeEx => signature!(Stdcall, Hresult, 5; Pointer(pvarg_dest), Pointer(pvar_src), Dword(lcid), Word(w_flags), Word(vt)),
        VariantCopy => signature!(Stdcall, Hresult, 2; Pointer(pvarg_dest), Pointer(pvarg_src)),
        VariantCopyInd => signature!(Stdcall, Hresult, 2; Pointer(pvar_dest), Pointer(pvarg_src)),
        VarBstrFromDate => signature!(Stdcall, Hresult, 4, words = 5),
        VarBstrFromR4 => signature!(Stdcall, Hresult, 4),
        VarBstrFromR8 => signature!(Stdcall, Hresult, 4, words = 5),
        VarDecFromDate => signature!(Stdcall, Hresult, 2, words = 3),
        VarDecFromR4 => signature!(Stdcall, Hresult, 2),
        VarDecFromR8 => signature!(Stdcall, Hresult, 2, words = 3),
        VarUdateFromDate => signature!(Stdcall, Hresult, 3, words = 4),
    } frames {
        SysAllocString | SysFreeString | SysStringByteLen | SysStringLen | VariantClear
        | VariantInit => Layout::stdcall(1),
        SysAllocStringByteLen | SysAllocStringLen | SysReAllocString | VarBoolFromI1
        | VarBoolFromI2 | VarBoolFromI4 | VarBoolFromR4 | VarBoolFromUI1 | VarBoolFromUI2
        | VarBoolFromUI4 | VarCyFromBool | VarCyFromI1 | VarCyFromI2 | VarCyFromI4 | VarCyFromR4
        | VarCyFromUI1 | VarCyFromUI2 | VarCyFromUI4 | VarDateFromBool | VarDateFromI1
        | VarDateFromI2 | VarDateFromI4 | VarDateFromR4 | VarDateFromUI1 | VarDateFromUI2
        | VarDateFromUI4 | VarDecAbs | VarDecFix | VarDecFromBool | VarDecFromI1 | VarDecFromI2
        | VarDecFromI4 | VarDecFromUI1 | VarDecFromUI2 | VarDecFromUI4 | VarDecInt | VarDecNeg
        | VarI1FromBool | VarI1FromI2 | VarI1FromI4 | VarI1FromR4 | VarI1FromUI1 | VarI1FromUI2
        | VarI1FromUI4 | VarI2FromBool | VarI2FromI1 | VarI2FromI4 | VarI2FromR4 | VarI2FromUI1
        | VarI2FromUI2 | VarI2FromUI4 | VarI4FromBool | VarI4FromI1 | VarI4FromI2 | VarI4FromR4
        | VarI4FromUI1 | VarI4FromUI2 | VarI4FromUI4 | VarI8FromBool | VarI8FromI1 | VarI8FromI2
        | VarI8FromR4 | VarI8FromUI1 | VarI8FromUI2 | VarI8FromUI4 | VarR4FromBool | VarR4FromI1
        | VarR4FromI2 | VarR4FromI4 | VarR4FromUI1 | VarR4FromUI2 | VarR4FromUI4 | VarR8FromBool
        | VarR8FromI1 | VarR8FromI2 | VarR8FromI4 | VarR8FromR4 | VarR8FromUI1 | VarR8FromUI2
        | VarR8FromUI4 | VarUI1FromBool | VarUI1FromI1 | VarUI1FromI2 | VarUI1FromI4
        | VarUI1FromR4 | VarUI1FromUI2 | VarUI1FromUI4 | VarUI2FromBool | VarUI2FromI1
        | VarUI2FromI2 | VarUI2FromI4 | VarUI2FromR4 | VarUI2FromUI1 | VarUI2FromUI4
        | VarUI4FromBool | VarUI4FromI1 | VarUI4FromI2 | VarUI4FromI4 | VarUI4FromR4
        | VarUI4FromUI1 | VarUI4FromUI2 | VarUI8FromBool | VarUI8FromI1 | VarUI8FromI2
        | VarUI8FromR4 | VarUI8FromUI1 | VarUI8FromUI2 | VarUI8FromUI4 => Layout::stdcall(2),
        SysReAllocStringLen | VarBoolFromDate | VarBoolFromI8 | VarBoolFromR8 | VarBoolFromUI8
        | VarCyAbs | VarCyFix | VarCyFromDate | VarCyFromI8 | VarCyFromR8 | VarCyFromUI8
        | VarCyInt | VarCyNeg | VarDateFromCy | VarDateFromI8 | VarDateFromR8 | VarDateFromUI8
        | VarDecCmpR8 | VarDecFromI8 | VarDecFromUI8 | VarDecRound | VarI1FromDate | VarI1FromI8
        | VarI1FromR8 | VarI1FromUI8 | VarI2FromDate | VarI2FromI8 | VarI2FromR8 | VarI2FromUI8
        | VarI4FromDate | VarI4FromI8 | VarI4FromR8 | VarI4FromUI8 | VarI8FromDate | VarI8FromR8
        | VarI8FromUI8 | VarR4CmpR8 | VarR4FromDate | VarR4FromI8 | VarR4FromR8 | VarR4FromUI8
        | VarR8FromDate | VarR8FromI8 | VarR8FromUI8 | VarUI1FromDate | VarUI1FromI8
        | VarUI1FromR8 | VarUI1FromUI8 | VarUI2FromDate | VarUI2FromI8 | VarUI2FromR8
        | VarUI2FromUI8 | VarUI4FromDate | VarUI4FromI8 | VarUI4FromR8 | VarUI4FromUI8
        | VarUI8FromDate | VarUI8FromI8 | VarUI8FromR8 | VariantTimeToSystemTime => Layout::stdcall(3),
        VarCyCmpR8 | VarCyMulI4 | VarCyRound | VarR8Round | VariantTimeToDosDateTime => Layout::stdcall(4),
        VarCyAdd | VarCyMul | VarCyMulI8 | VarCySub | VarR8Pow => Layout::stdcall(5),
    }
}
