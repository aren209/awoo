use std::ffi::c_void;
use std::mem::{size_of, ManuallyDrop, MaybeUninit};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;

use dictator_protocol::GlassStrength;
use tiny_skia::Pixmap;
use windows::core::{GUID, HRESULT, HSTRING, IInspectable, IUnknown, IUnknown_Vtbl, Interface, PCWSTR};
use windows::Foundation::Numerics::{Matrix3x2, Vector2};
use windows::Foundation::{IPropertyValue, PropertyValue};
use windows::Graphics::DirectX::{DirectXAlphaMode, DirectXPixelFormat};
use windows::Graphics::Effects::{
    IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectSource_Vtbl, IGraphicsEffect_Vtbl,
};
use windows::System::DispatcherQueueController;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::{
    CompositionDrawingSurface, CompositionEffectBrush, CompositionEffectSourceParameter,
    CompositionGraphicsDevice, CompositionRoundedRectangleGeometry, CompositionStretch,
    CompositionSurfaceBrush, Compositor, ContainerVisual, SpriteVisual,
};
use windows::UI::ViewManagement::{UIColorType, UISettings};
use windows::Win32::Foundation::{
    E_INVALIDARG, E_NOINTERFACE, E_POINTER, HWND, POINT, RPC_E_CHANGED_MODE, S_OK,
};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_BORDER_MODE_HARD, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
    D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    CLSID_D2D1GaussianBlur, CLSID_D2D1Saturation, D2D1CreateFactory, ID2D1Bitmap1, ID2D1Device,
    ID2D1DeviceContext, ID2D1Factory1, D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_PROPERTIES1,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_GAUSSIANBLUR_OPTIMIZATION_BALANCED,
    D2D1_GAUSSIANBLUR_PROP_BORDER_MODE, D2D1_GAUSSIANBLUR_PROP_OPTIMIZATION,
    D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION, D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
    D2D1_PRIMITIVE_BLEND_COPY, D2D1_SATURATION_PROP_SATURATION,
};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::Dwm::{
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMWINDOWATTRIBUTE,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows::Win32::System::WinRT::Composition::{
    ICompositionDrawingSurfaceInterop, ICompositionGraphicsDeviceInterop, ICompositorDesktopInterop,
    ICompositorInterop,
};
use windows::Win32::System::WinRT::Graphics::Direct2D::{
    IGraphicsEffectD2D1Interop, IGraphicsEffectD2D1Interop_Vtbl, GRAPHICS_EFFECT_PROPERTY_MAPPING,
    GRAPHICS_EFFECT_PROPERTY_MAPPING_DIRECT,
};
use windows::Win32::System::WinRT::{
    CreateDispatcherQueueController, DispatcherQueueOptions, DQTAT_COM_NONE, DQTAT_COM_STA,
    DQTYPE_THREAD_CURRENT,
};
use windows::Win32::UI::Controls::MARGINS;

const DWMWA_USE_HOSTBACKDROPBRUSH: DWMWINDOWATTRIBUTE = DWMWINDOWATTRIBUTE(17);
const D2DERR_RECREATE_TARGET_CODE: i32 = -2003238900; // 0x8899000C

/// Returns `true` when Windows 11 is using Light theme for apps (`AppsUseLightTheme == 1`).
pub fn detect_system_light_theme() -> bool {
    let mut val: u32 = 0;
    let mut size: u32 = size_of::<u32>() as u32;
    let subkey = windows::core::w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let value_name = windows::core::w!("AppsUseLightTheme");
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey,
            value_name,
            RRF_RT_REG_DWORD,
            None,
            Some(&mut val as *mut u32 as *mut c_void),
            Some(&mut size),
        )
    };
    if status.is_ok() {
        return val != 0;
    }

    if let Ok(ui) = UISettings::new() {
        if let Ok(bg) = ui.GetColorValue(UIColorType::Background) {
            let luma = 0.299 * bg.R as f32 + 0.587 * bg.G as f32 + 0.114 * bg.B as f32;
            return luma > 128.0;
        }
    }
    false
}

/// Returns `true` if Windows transparency / advanced effects are currently enabled.
pub fn advanced_effects_enabled() -> bool {
    match UISettings::new() {
        Ok(ui) => ui.AdvancedEffectsEnabled().unwrap_or(true),
        Err(_) => true,
    }
}

#[derive(Clone, Copy)]
enum EffectPropValue {
    F32(f32),
    U32(u32),
}

/// Manual COM object implementing `IGraphicsEffect`, `IGraphicsEffectSource`, and `IGraphicsEffectD2D1Interop`.
#[repr(C)]
struct ComD2DEffect {
    vptr_effect: *const IGraphicsEffect_Vtbl,
    vptr_source: *const IGraphicsEffectSource_Vtbl,
    vptr_interop: *const IGraphicsEffectD2D1Interop_Vtbl,
    ref_count: AtomicU32,
    name: Mutex<HSTRING>,
    effect_id: GUID,
    props: Vec<(u32, &'static str, EffectPropValue)>,
    source: IGraphicsEffectSource,
}

impl ComD2DEffect {
    fn new_gaussian_blur(blur_amount: f32, source: IGraphicsEffectSource) -> IGraphicsEffectSource {
        let obj = Box::new(Self {
            vptr_effect: &EFFECT_VTBL,
            vptr_source: &SOURCE_VTBL,
            vptr_interop: &INTEROP_VTBL,
            ref_count: AtomicU32::new(1),
            name: Mutex::new(HSTRING::from("GaussianBlur")),
            effect_id: CLSID_D2D1GaussianBlur,
            props: vec![
                (
                    D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32,
                    "BlurAmount",
                    EffectPropValue::F32(blur_amount),
                ),
                (
                    D2D1_GAUSSIANBLUR_PROP_OPTIMIZATION.0 as u32,
                    "Optimization",
                    EffectPropValue::U32(D2D1_GAUSSIANBLUR_OPTIMIZATION_BALANCED.0 as u32),
                ),
                (
                    D2D1_GAUSSIANBLUR_PROP_BORDER_MODE.0 as u32,
                    "BorderMode",
                    EffectPropValue::U32(D2D1_BORDER_MODE_HARD.0 as u32),
                ),
            ],
            source,
        });
        let raw = Box::into_raw(obj);
        unsafe {
            let iface_ptr = (raw as *mut *const c_void).add(1) as *mut c_void;
            IGraphicsEffectSource::from_raw(iface_ptr)
        }
    }

    fn new_saturation(saturation: f32, source: IGraphicsEffectSource) -> IGraphicsEffect {
        let obj = Box::new(Self {
            vptr_effect: &EFFECT_VTBL,
            vptr_source: &SOURCE_VTBL,
            vptr_interop: &INTEROP_VTBL,
            ref_count: AtomicU32::new(1),
            name: Mutex::new(HSTRING::from("Saturation")),
            effect_id: CLSID_D2D1Saturation,
            props: vec![(
                D2D1_SATURATION_PROP_SATURATION.0 as u32,
                "Saturation",
                EffectPropValue::F32(saturation),
            )],
            source,
        });
        let raw = Box::into_raw(obj);
        unsafe { IGraphicsEffect::from_raw(raw as *mut c_void) }
    }

    unsafe fn from_slot<'a>(this: *mut c_void, slot: usize) -> &'a Self {
        let base = (this as *const *const c_void).sub(slot) as *const Self;
        &*base
    }

    unsafe fn query_interface(this: *mut c_void, slot: usize, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
        if out.is_null() || iid.is_null() {
            return E_POINTER;
        }
        let base = (this as *const *const c_void).sub(slot) as *mut Self;
        let g = &*iid;
        let target_slot = if *g == IUnknown::IID || *g == IInspectable::IID || *g == IGraphicsEffect::IID {
            Some(0usize)
        } else if *g == IGraphicsEffectSource::IID {
            Some(1usize)
        } else if *g == IGraphicsEffectD2D1Interop::IID {
            Some(2usize)
        } else {
            None
        };

        if let Some(s) = target_slot {
            (*base).ref_count.fetch_add(1, Ordering::Relaxed);
            *out = (base as *mut *const c_void).add(s) as *mut c_void;
            S_OK
        } else {
            *out = std::ptr::null_mut();
            E_NOINTERFACE
        }
    }

    unsafe fn add_ref(this: *mut c_void, slot: usize) -> u32 {
        let base = (this as *const *const c_void).sub(slot) as *const Self;
        (*base).ref_count.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe fn release(this: *mut c_void, slot: usize) -> u32 {
        let base = (this as *const *const c_void).sub(slot) as *mut Self;
        let prev = (*base).ref_count.fetch_sub(1, Ordering::Release);
        if prev == 1 {
            std::sync::atomic::fence(Ordering::Acquire);
            drop(Box::from_raw(base));
            0
        } else {
            prev - 1
        }
    }
}

unsafe extern "system" fn qi_0(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    ComD2DEffect::query_interface(this, 0, iid, out)
}
unsafe extern "system" fn ar_0(this: *mut c_void) -> u32 {
    ComD2DEffect::add_ref(this, 0)
}
unsafe extern "system" fn rl_0(this: *mut c_void) -> u32 {
    ComD2DEffect::release(this, 0)
}

unsafe extern "system" fn qi_1(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    ComD2DEffect::query_interface(this, 1, iid, out)
}
unsafe extern "system" fn ar_1(this: *mut c_void) -> u32 {
    ComD2DEffect::add_ref(this, 1)
}
unsafe extern "system" fn rl_1(this: *mut c_void) -> u32 {
    ComD2DEffect::release(this, 1)
}

unsafe extern "system" fn qi_2(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    ComD2DEffect::query_interface(this, 2, iid, out)
}
unsafe extern "system" fn ar_2(this: *mut c_void) -> u32 {
    ComD2DEffect::add_ref(this, 2)
}
unsafe extern "system" fn rl_2(this: *mut c_void) -> u32 {
    ComD2DEffect::release(this, 2)
}

unsafe extern "system" fn insp_get_iids(
    _: *mut c_void,
    count: *mut u32,
    values: *mut *mut GUID,
) -> HRESULT {
    if count.is_null() || values.is_null() {
        return E_POINTER;
    }
    *count = 0;
    *values = std::ptr::null_mut();
    S_OK
}

unsafe extern "system" fn insp_get_runtime_class_name(
    _: *mut c_void,
    value: *mut *mut c_void,
) -> HRESULT {
    if value.is_null() {
        return E_POINTER;
    }
    let h = ManuallyDrop::new(HSTRING::from("Windows.Graphics.Effects.IGraphicsEffect"));
    *value = std::mem::transmute_copy(&*h);
    S_OK
}

unsafe extern "system" fn insp_get_trust_level(_: *mut c_void, value: *mut i32) -> HRESULT {
    if value.is_null() {
        return E_POINTER;
    }
    *value = 0; // BaseTrust
    S_OK
}

unsafe extern "system" fn eff_get_name(
    this: *mut c_void,
    result: *mut MaybeUninit<HSTRING>,
) -> HRESULT {
    if result.is_null() {
        return E_POINTER;
    }
    let me = ComD2DEffect::from_slot(this, 0);
    let h = me.name.lock().map(|g| g.clone()).unwrap_or_default();
    result.write(MaybeUninit::new(h));
    S_OK
}

unsafe extern "system" fn eff_set_name(
    this: *mut c_void,
    name: MaybeUninit<HSTRING>,
) -> HRESULT {
    let me = ComD2DEffect::from_slot(this, 0);
    let borrowed: &HSTRING = std::mem::transmute(&name);
    if let Ok(mut g) = me.name.lock() {
        *g = borrowed.clone();
    }
    S_OK
}

unsafe extern "system" fn interop_get_effect_id(this: *mut c_void, id: *mut GUID) -> HRESULT {
    if id.is_null() {
        return E_POINTER;
    }
    let me = ComD2DEffect::from_slot(this, 2);
    *id = me.effect_id;
    S_OK
}

unsafe extern "system" fn interop_get_named_prop(
    this: *mut c_void,
    name: PCWSTR,
    index: *mut u32,
    mapping: *mut GRAPHICS_EFFECT_PROPERTY_MAPPING,
) -> HRESULT {
    let me = ComD2DEffect::from_slot(this, 2);
    let name_str = name.to_string().unwrap_or_default();
    if let Some((idx, _, _)) = me.props.iter().find(|(_, n, _)| *n == name_str) {
        if !index.is_null() {
            *index = *idx;
        }
        if !mapping.is_null() {
            *mapping = GRAPHICS_EFFECT_PROPERTY_MAPPING_DIRECT;
        }
        S_OK
    } else {
        E_INVALIDARG
    }
}

unsafe extern "system" fn interop_get_prop_count(this: *mut c_void, count: *mut u32) -> HRESULT {
    if count.is_null() {
        return E_POINTER;
    }
    let me = ComD2DEffect::from_slot(this, 2);
    *count = me.props.len() as u32;
    S_OK
}

unsafe extern "system" fn interop_get_prop(
    this: *mut c_void,
    index: u32,
    value: *mut *mut c_void,
) -> HRESULT {
    if value.is_null() {
        return E_POINTER;
    }
    let me = ComD2DEffect::from_slot(this, 2);
    let Some((_, _, prop_val)) = me.props.iter().find(|(i, _, _)| *i == index) else {
        return E_INVALIDARG;
    };
    let res = match *prop_val {
        EffectPropValue::F32(v) => PropertyValue::CreateSingle(v),
        EffectPropValue::U32(v) => PropertyValue::CreateUInt32(v),
    };
    match res.and_then(|insp| insp.cast::<IPropertyValue>()) {
        Ok(pv) => {
            let md = ManuallyDrop::new(pv);
            *value = md.as_raw();
            S_OK
        }
        Err(e) => e.code(),
    }
}

unsafe extern "system" fn interop_get_source(
    this: *mut c_void,
    index: u32,
    source: *mut *mut c_void,
) -> HRESULT {
    if source.is_null() {
        return E_POINTER;
    }
    if index != 0 {
        return E_INVALIDARG;
    }
    let me = ComD2DEffect::from_slot(this, 2);
    let cloned = ManuallyDrop::new(me.source.clone());
    *source = cloned.as_raw();
    S_OK
}

unsafe extern "system" fn interop_get_source_count(this: *mut c_void, count: *mut u32) -> HRESULT {
    if count.is_null() {
        return E_POINTER;
    }
    let _ = ComD2DEffect::from_slot(this, 2);
    *count = 1;
    S_OK
}

static EFFECT_VTBL: IGraphicsEffect_Vtbl = IGraphicsEffect_Vtbl {
    base__: windows::core::IInspectable_Vtbl {
        base: IUnknown_Vtbl {
            QueryInterface: qi_0,
            AddRef: ar_0,
            Release: rl_0,
        },
        GetIids: insp_get_iids,
        GetRuntimeClassName: insp_get_runtime_class_name,
        GetTrustLevel: insp_get_trust_level,
    },
    Name: eff_get_name,
    SetName: eff_set_name,
};

static SOURCE_VTBL: IGraphicsEffectSource_Vtbl = IGraphicsEffectSource_Vtbl {
    base__: windows::core::IInspectable_Vtbl {
        base: IUnknown_Vtbl {
            QueryInterface: qi_1,
            AddRef: ar_1,
            Release: rl_1,
        },
        GetIids: insp_get_iids,
        GetRuntimeClassName: insp_get_runtime_class_name,
        GetTrustLevel: insp_get_trust_level,
    },
};

static INTEROP_VTBL: IGraphicsEffectD2D1Interop_Vtbl = IGraphicsEffectD2D1Interop_Vtbl {
    base__: IUnknown_Vtbl {
        QueryInterface: qi_2,
        AddRef: ar_2,
        Release: rl_2,
    },
    GetEffectId: interop_get_effect_id,
    GetNamedPropertyMapping: interop_get_named_prop,
    GetPropertyCount: interop_get_prop_count,
    GetProperty: interop_get_prop,
    GetSource: interop_get_source,
    GetSourceCount: interop_get_source_count,
};

fn blur_sigma_for(strength: GlassStrength) -> f32 {
    match strength {
        GlassStrength::Subtle => 14.0,
        GlassStrength::Balanced => 19.0,
        GlassStrength::Frosted => 24.0,
    }
}

fn ensure_thread_com_and_dispatcher() -> std::result::Result<Option<DispatcherQueueController>, String> {
    unsafe {
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        if hr.is_err() && hr != RPC_E_CHANGED_MODE {
            return Err(format!("CoInitializeEx failed: {hr:?}"));
        }
    }

    if windows::System::DispatcherQueue::GetForCurrentThread().is_ok() {
        return Ok(None);
    }

    let try_create = |apt| unsafe {
        CreateDispatcherQueueController(DispatcherQueueOptions {
            dwSize: size_of::<DispatcherQueueOptions>() as u32,
            threadType: DQTYPE_THREAD_CURRENT,
            apartmentType: apt,
        })
    };

    match try_create(DQTAT_COM_STA) {
        Ok(ctrl) => Ok(Some(ctrl)),
        Err(_) => match try_create(DQTAT_COM_NONE) {
            Ok(ctrl) => Ok(Some(ctrl)),
            Err(err) => Err(format!("CreateDispatcherQueueController failed: {err}")),
        },
    }
}

fn create_d3d_and_d2d_device() -> std::result::Result<(ID3D11Device, ID2D1Device), String> {
    unsafe {
        let mut d3d_dev: Option<ID3D11Device> = None;
        let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
        let res = D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            None,
            flags,
            None,
            D3D11_SDK_VERSION,
            Some(&mut d3d_dev),
            None,
            None,
        );
        if res.is_err() || d3d_dev.is_none() {
            d3d_dev = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_WARP,
                None,
                flags,
                None,
                D3D11_SDK_VERSION,
                Some(&mut d3d_dev),
                None,
                None,
            )
            .map_err(|e| format!("D3D11CreateDevice(WARP) failed: {e}"))?;
        }
        let d3d_dev = d3d_dev.ok_or_else(|| "D3D11CreateDevice returned null".to_string())?;
        let dxgi_dev: IDXGIDevice = d3d_dev
            .cast()
            .map_err(|e| format!("ID3D11Device -> IDXGIDevice failed: {e}"))?;

        let d2d_factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
            .map_err(|e| format!("D2D1CreateFactory failed: {e}"))?;
        let d2d_dev = d2d_factory
            .CreateDevice(&dxgi_dev)
            .map_err(|e| format!("ID2D1Factory1::CreateDevice failed: {e}"))?;
        Ok((d3d_dev, d2d_dev))
    }
}

fn build_backdrop_effect_brush(
    compositor: &Compositor,
    blur_sigma: f32,
) -> std::result::Result<CompositionEffectBrush, String> {
    let param_name = HSTRING::from("backdrop");
    let source_param = CompositionEffectSourceParameter::Create(&param_name)
        .map_err(|e| format!("CompositionEffectSourceParameter::Create failed: {e}"))?;
    let source_iface: IGraphicsEffectSource = source_param
        .cast()
        .map_err(|e| format!("source_param cast failed: {e}"))?;

    let blur_effect = ComD2DEffect::new_gaussian_blur(blur_sigma, source_iface);
    let sat_effect = ComD2DEffect::new_saturation(1.45, blur_effect);

    let factory = compositor
        .CreateEffectFactory(&sat_effect)
        .map_err(|e| format!("CreateEffectFactory failed: {e}"))?;
    let brush = factory
        .CreateBrush()
        .map_err(|e| format!("EffectFactory::CreateBrush failed: {e}"))?;
    let host_backdrop = compositor
        .CreateHostBackdropBrush()
        .map_err(|e| format!("CreateHostBackdropBrush failed: {e}"))?;
    brush
        .SetSourceParameter(&param_name, &host_backdrop)
        .map_err(|e| format!("SetSourceParameter(backdrop) failed: {e}"))?;
    Ok(brush)
}

/// Native Windows 11 Liquid Glass composition pipeline for a fixed-size HUD HWND.
pub struct CompositionGlass {
    _dq_controller: Option<DispatcherQueueController>,
    compositor: Compositor,
    _target: DesktopWindowTarget,
    root: ContainerVisual,
    backdrop_visual: SpriteVisual,
    pill_geom: CompositionRoundedRectangleGeometry,
    fg_visual: SpriteVisual,
    gfx_device: CompositionGraphicsDevice,
    fg_surface: CompositionDrawingSurface,
    fg_brush: CompositionSurfaceBrush,
    _d3d_device: ID3D11Device,
    _d2d_device: ID2D1Device,
    staging_bitmap: Option<ID2D1Bitmap1>,
    staging_size: (u32, u32),
    surface_size: (u32, u32),
    bgra_scratch: Vec<u8>,
    current_strength: GlassStrength,
}

impl CompositionGlass {
    /// Initializes `Windows.UI.Composition` HostBackdropBrush + 2-visual tree for `hwnd`.
    pub fn new(
        hwnd: HWND,
        canvas_w: u32,
        canvas_h: u32,
        strength: GlassStrength,
    ) -> std::result::Result<Self, String> {
        if !advanced_effects_enabled() {
            return Err("Windows transparency effects are disabled".to_string());
        }

        unsafe {
            let margins = MARGINS {
                cxLeftWidth: -1,
                cxRightWidth: -1,
                cyTopHeight: -1,
                cyBottomHeight: -1,
            };
            DwmExtendFrameIntoClientArea(hwnd, &margins)
                .map_err(|e| format!("DwmExtendFrameIntoClientArea failed: {e}"))?;

            let enable: i32 = 1;
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_HOSTBACKDROPBRUSH,
                &enable as *const i32 as *const c_void,
                size_of::<i32>() as u32,
            )
            .map_err(|e| format!("DWMWA_USE_HOSTBACKDROPBRUSH not supported: {e}"))?;
        }

        let dq_controller = ensure_thread_com_and_dispatcher()?;
        let compositor =
            Compositor::new().map_err(|e| format!("Compositor::new failed: {e}"))?;

        let desktop_interop: ICompositorDesktopInterop = compositor
            .cast()
            .map_err(|e| format!("ICompositorDesktopInterop cast failed: {e}"))?;
        let target = unsafe { desktop_interop.CreateDesktopWindowTarget(hwnd, true) }
            .map_err(|e| format!("CreateDesktopWindowTarget failed: {e}"))?;

        let root = compositor
            .CreateContainerVisual()
            .map_err(|e| format!("CreateContainerVisual failed: {e}"))?;
        root.SetSize(Vector2 {
            X: canvas_w as f32,
            Y: canvas_h as f32,
        })
        .map_err(|e| format!("root.SetSize failed: {e}"))?;
        target
            .SetRoot(&root)
            .map_err(|e| format!("target.SetRoot failed: {e}"))?;

        let backdrop_brush = build_backdrop_effect_brush(&compositor, blur_sigma_for(strength))?;
        let pill_geom = compositor
            .CreateRoundedRectangleGeometry()
            .map_err(|e| format!("CreateRoundedRectangleGeometry failed: {e}"))?;
        let clip = compositor
            .CreateGeometricClip()
            .map_err(|e| format!("CreateGeometricClip failed: {e}"))?;
        clip.SetGeometry(&pill_geom)
            .map_err(|e| format!("clip.SetGeometry failed: {e}"))?;

        let backdrop_visual = compositor
            .CreateSpriteVisual()
            .map_err(|e| format!("CreateSpriteVisual(backdrop) failed: {e}"))?;
        backdrop_visual
            .SetSize(Vector2 {
                X: canvas_w as f32,
                Y: canvas_h as f32,
            })
            .map_err(|e| format!("backdrop_visual.SetSize failed: {e}"))?;
        backdrop_visual
            .SetBrush(&backdrop_brush)
            .map_err(|e| format!("backdrop_visual.SetBrush failed: {e}"))?;
        backdrop_visual
            .SetClip(&clip)
            .map_err(|e| format!("backdrop_visual.SetClip failed: {e}"))?;

        let (d3d_device, d2d_device) = create_d3d_and_d2d_device()?;
        let comp_interop: ICompositorInterop = compositor
            .cast()
            .map_err(|e| format!("ICompositorInterop cast failed: {e}"))?;
        let gfx_device = unsafe { comp_interop.CreateGraphicsDevice(&d2d_device) }
            .map_err(|e| format!("CreateGraphicsDevice failed: {e}"))?;

        let w = canvas_w.max(1);
        let h = canvas_h.max(1);
        let fg_surface = gfx_device
            .CreateDrawingSurface(
                windows::Foundation::Size {
                    Width: w as f32,
                    Height: h as f32,
                },
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                DirectXAlphaMode::Premultiplied,
            )
            .map_err(|e| format!("CreateDrawingSurface failed: {e}"))?;

        let fg_brush = compositor
            .CreateSurfaceBrushWithSurface(&fg_surface)
            .map_err(|e| format!("CreateSurfaceBrushWithSurface failed: {e}"))?;
        fg_brush
            .SetStretch(CompositionStretch::None)
            .map_err(|e| format!("fg_brush.SetStretch failed: {e}"))?;

        let fg_visual = compositor
            .CreateSpriteVisual()
            .map_err(|e| format!("CreateSpriteVisual(fg) failed: {e}"))?;
        fg_visual
            .SetSize(Vector2 {
                X: w as f32,
                Y: h as f32,
            })
            .map_err(|e| format!("fg_visual.SetSize failed: {e}"))?;
        fg_visual
            .SetBrush(&fg_brush)
            .map_err(|e| format!("fg_visual.SetBrush failed: {e}"))?;

        let children = root
            .Children()
            .map_err(|e| format!("root.Children failed: {e}"))?;
        children
            .InsertAtTop(&backdrop_visual)
            .map_err(|e| format!("InsertAtTop(backdrop) failed: {e}"))?;
        children
            .InsertAtTop(&fg_visual)
            .map_err(|e| format!("InsertAtTop(fg) failed: {e}"))?;

        Ok(Self {
            _dq_controller: dq_controller,
            compositor,
            _target: target,
            root,
            backdrop_visual,
            pill_geom,
            fg_visual,
            gfx_device,
            fg_surface,
            fg_brush,
            _d3d_device: d3d_device,
            _d2d_device: d2d_device,
            staging_bitmap: None,
            staging_size: (0, 0),
            surface_size: (w, h),
            bgra_scratch: Vec::with_capacity((w * h * 4) as usize),
            current_strength: strength,
        })
    }

    pub fn set_glass_strength(&mut self, strength: GlassStrength) {
        if self.current_strength == strength {
            return;
        }
        match build_backdrop_effect_brush(&self.compositor, blur_sigma_for(strength)) {
            Ok(brush) => {
                if self.backdrop_visual.SetBrush(&brush).is_ok() {
                    self.current_strength = strength;
                }
            }
            Err(err) => {
                log::warn!("Failed to update glass blur strength: {err}");
            }
        }
    }

    pub fn resize_canvas(&mut self, canvas_w: u32, canvas_h: u32) -> std::result::Result<(), String> {
        let w = canvas_w.max(1);
        let h = canvas_h.max(1);
        if self.surface_size == (w, h) {
            return Ok(());
        }

        let size_v2 = Vector2 {
            X: w as f32,
            Y: h as f32,
        };
        let _ = self.root.SetSize(size_v2);
        let _ = self.backdrop_visual.SetSize(size_v2);
        let _ = self.fg_visual.SetSize(size_v2);

        self.fg_surface
            .Resize(windows::Graphics::SizeInt32 {
                Width: w as i32,
                Height: h as i32,
            })
            .map_err(|e| format!("fg_surface.Resize failed: {e}"))?;
        self.surface_size = (w, h);
        self.staging_bitmap = None;
        self.staging_size = (0, 0);
        Ok(())
    }

    fn recreate_graphics_device(&mut self) -> std::result::Result<(), String> {
        let (d3d, d2d) = create_d3d_and_d2d_device()?;
        let gfx_interop: ICompositionGraphicsDeviceInterop = self
            .gfx_device
            .cast()
            .map_err(|e| format!("ICompositionGraphicsDeviceInterop cast failed: {e}"))?;
        unsafe { gfx_interop.SetRenderingDevice(&d2d) }
            .map_err(|e| format!("SetRenderingDevice failed: {e}"))?;
        self._d3d_device = d3d;
        self._d2d_device = d2d;
        self.staging_bitmap = None;
        self.staging_size = (0, 0);

        let (w, h) = self.surface_size;
        self.fg_surface = self
            .gfx_device
            .CreateDrawingSurface(
                windows::Foundation::Size {
                    Width: w as f32,
                    Height: h as f32,
                },
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                DirectXAlphaMode::Premultiplied,
            )
            .map_err(|e| format!("Recreate CreateDrawingSurface failed: {e}"))?;
        let _ = self.fg_brush.SetSurface(&self.fg_surface);
        Ok(())
    }

    /// Updates the pill clip geometry and uploads `pixmap` (premultiplied RGBA) into the foreground surface.
    pub fn present(
        &mut self,
        pixmap: &Pixmap,
        pill_x: f32,
        pill_y: f32,
        pill_w: f32,
        pill_h: f32,
        show_backdrop: bool,
    ) -> std::result::Result<(), String> {
        let w = pixmap.width().max(1);
        let h = pixmap.height().max(1);
        if self.surface_size != (w, h) {
            self.resize_canvas(w, h)?;
        }

        let _ = self.backdrop_visual.SetIsVisible(show_backdrop);
        if show_backdrop {
            let r = pill_h * 0.5;
            let _ = self.pill_geom.SetOffset(Vector2 {
                X: pill_x,
                Y: pill_y,
            });
            let _ = self.pill_geom.SetSize(Vector2 {
                X: pill_w,
                Y: pill_h,
            });
            let _ = self.pill_geom.SetCornerRadius(Vector2 { X: r, Y: r });
        }

        swizzle_premul_rgba_to_bgra(pixmap.data(), &mut self.bgra_scratch);

        for attempt in 0..2 {
            match self.upload_bgra_to_surface(w, h) {
                Ok(()) => return Ok(()),
                Err(code)
                    if attempt == 0
                        && (code == DXGI_ERROR_DEVICE_REMOVED.0
                            || code == DXGI_ERROR_DEVICE_RESET.0
                            || code == D2DERR_RECREATE_TARGET_CODE) =>
                {
                    log::warn!("D3D/D2D device lost ({code:#x}); recreating CompositionGraphicsDevice");
                    self.recreate_graphics_device()?;
                }
                Err(code) => {
                    return Err(format!("Composition surface upload failed: {code:#x}"));
                }
            }
        }
        Ok(())
    }

    fn upload_bgra_to_surface(&mut self, w: u32, h: u32) -> std::result::Result<(), i32> {
        let interop: ICompositionDrawingSurfaceInterop = self
            .fg_surface
            .cast()
            .map_err(|e| e.code().0)?;
        let mut offset = POINT::default();
        let d2d_ctx: ID2D1DeviceContext = unsafe { interop.BeginDraw(None, &mut offset) }
            .map_err(|e| e.code().0)?;

        // CRITICAL: Never call d2d_ctx.BeginDraw() or d2d_ctx.EndDraw() inside surface_interop.BeginDraw()!
        let draw_res = (|| -> std::result::Result<(), i32> {
            unsafe {
                let translation = Matrix3x2 {
                    M11: 1.0,
                    M12: 0.0,
                    M21: 0.0,
                    M22: 1.0,
                    M31: offset.x as f32,
                    M32: offset.y as f32,
                };
                d2d_ctx.SetTransform(&translation);

                let need_new_bitmap = self.staging_bitmap.is_none() || self.staging_size != (w, h);
                if need_new_bitmap {
                    let props = D2D1_BITMAP_PROPERTIES1 {
                        pixelFormat: D2D1_PIXEL_FORMAT {
                            format: DXGI_FORMAT_B8G8R8A8_UNORM,
                            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                        },
                        dpiX: 96.0,
                        dpiY: 96.0,
                        bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                        ..Default::default()
                    };
                    let bmp = d2d_ctx
                        .CreateBitmap(
                            D2D_SIZE_U {
                                width: w,
                                height: h,
                            },
                            Some(self.bgra_scratch.as_ptr() as *const c_void),
                            w * 4,
                            &props,
                        )
                        .map_err(|e| e.code().0)?;
                    self.staging_bitmap = Some(bmp);
                    self.staging_size = (w, h);
                } else if let Some(bmp) = &self.staging_bitmap {
                    bmp.CopyFromMemory(
                        None,
                        self.bgra_scratch.as_ptr() as *const c_void,
                        w * 4,
                    )
                    .map_err(|e| e.code().0)?;
                }

                if let Some(bmp) = &self.staging_bitmap {
                    d2d_ctx.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_COPY);
                    let dst_rect = D2D_RECT_F {
                        left: 0.0,
                        top: 0.0,
                        right: w as f32,
                        bottom: h as f32,
                    };
                    d2d_ctx.DrawBitmap(
                        bmp,
                        Some(&dst_rect),
                        1.0,
                        D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                        Some(&dst_rect),
                        None,
                    );
                } else {
                    d2d_ctx.Clear(Some(&D2D1_COLOR_F {
                        r: 0.0,
                        g: 0.0,
                        b: 0.0,
                        a: 0.0,
                    }));
                }
            }
            Ok(())
        })();

        let end_res = unsafe { interop.EndDraw() };
        draw_res?;
        end_res.map_err(|e| e.code().0)?;
        Ok(())
    }
}

fn swizzle_premul_rgba_to_bgra(src: &[u8], dst: &mut Vec<u8>) {
    dst.resize(src.len(), 0);
    for (s, d) in src.as_chunks::<4>().0.iter().zip(dst.as_chunks_mut::<4>().0.iter_mut()) {
        d[0] = s[2]; // B
        d[1] = s[1]; // G
        d[2] = s[0]; // R
        d[3] = s[3]; // A
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn com_d2d_effect_vtables_work_safely() {
        let param_name = HSTRING::from("backdrop");
        let source_param = CompositionEffectSourceParameter::Create(&param_name).unwrap();
        let source_iface: IGraphicsEffectSource = source_param.cast().unwrap();

        let blur = ComD2DEffect::new_gaussian_blur(19.0, source_iface);
        let sat = ComD2DEffect::new_saturation(1.45, blur);

        let interop: IGraphicsEffectD2D1Interop = sat.cast().expect("QI IGraphicsEffectD2D1Interop");
        unsafe {
            assert_eq!(interop.GetEffectId().unwrap(), CLSID_D2D1Saturation);
            assert_eq!(interop.GetPropertyCount().unwrap(), 1);
            assert_eq!(interop.GetSourceCount().unwrap(), 1);
            let pv = interop.GetProperty(0).unwrap();
            assert!((pv.GetSingle().unwrap() - 1.45).abs() < 1e-4);

            let mut idx = 99u32;
            let mut map = GRAPHICS_EFFECT_PROPERTY_MAPPING(0);
            interop
                .GetNamedPropertyMapping(windows::core::w!("Saturation"), &mut idx, &mut map)
                .unwrap();
            assert_eq!(idx, D2D1_SATURATION_PROP_SATURATION.0 as u32);
            assert_eq!(map, GRAPHICS_EFFECT_PROPERTY_MAPPING_DIRECT);

            let blur_src = interop.GetSource(0).unwrap();
            let blur_interop: IGraphicsEffectD2D1Interop = blur_src.cast().unwrap();
            assert_eq!(blur_interop.GetEffectId().unwrap(), CLSID_D2D1GaussianBlur);
            assert_eq!(blur_interop.GetPropertyCount().unwrap(), 3);
            assert_eq!(blur_interop.GetProperty(0).unwrap().GetSingle().unwrap(), 19.0);
            assert_eq!(
                blur_interop.GetProperty(2).unwrap().GetUInt32().unwrap(),
                D2D1_BORDER_MODE_HARD.0 as u32
            );
        }

        // Also exercise Win11 theme & effects queries without panicking.
        let _ = detect_system_light_theme();
        let _ = advanced_effects_enabled();
    }
}
