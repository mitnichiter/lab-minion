use super::*;
use windows::Win32::{
    Foundation::RECT,
    Graphics::Dxgi::Common::{
        DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
        DXGI_RATIONAL,
    },
};

/// Same-device GPU conversion; tracked allocator samples stay leased while the encoder owns them.
pub(super) struct Converter {
    video: ID3D11VideoDevice,
    context: ID3D11VideoContext,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    samples: VideoSamples,
    cpu: Option<IMFMediaBuffer>,
    bytes: u32,
}

impl Converter {
    pub(super) fn new(
        device: &ID3D11Device,
        config: VideoConfig,
        source: (u32, u32),
        output: (u32, u32),
        manager: &IMFDXGIDeviceManager,
        software: bool,
        rotation: u32,
    ) -> Result<Self> {
        unsafe {
            let video: ID3D11VideoDevice = device.cast().context("D3D11 video device")?;
            let context: ID3D11VideoContext = device
                .GetImmediateContext()?
                .cast()
                .context("D3D11 video context")?;
            let rate = DXGI_RATIONAL {
                Numerator: config.target_fps,
                Denominator: 1,
            };
            let description = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: rate,
                InputWidth: source.0,
                InputHeight: source.1,
                OutputFrameRate: rate,
                OutputWidth: output.0,
                OutputHeight: output.1,
                Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
            };
            let enumerator = video
                .CreateVideoProcessorEnumerator(&description)
                .context("CreateVideoProcessorEnumerator")?;
            let processor = video
                .CreateVideoProcessor(&enumerator, 0)
                .context("CreateVideoProcessor")?;
            let source_rect = RECT {
                left: 0,
                top: 0,
                right: source.0 as i32,
                bottom: source.1 as i32,
            };
            let output_rect = RECT {
                left: 0,
                top: 0,
                right: output.0 as i32,
                bottom: output.1 as i32,
            };
            context.VideoProcessorSetStreamFrameFormat(
                &processor,
                0,
                D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            );
            context.VideoProcessorSetStreamSourceRect(&processor, 0, true, Some(&source_rect));
            context.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&output_rect));
            context.VideoProcessorSetOutputTargetRect(&processor, true, Some(&output_rect));
            let rotation = match rotation {
                0 => D3D11_VIDEO_PROCESSOR_ROTATION_IDENTITY,
                90 => D3D11_VIDEO_PROCESSOR_ROTATION_90,
                180 => D3D11_VIDEO_PROCESSOR_ROTATION_180,
                270 => D3D11_VIDEO_PROCESSOR_ROTATION_270,
                _ => bail!("Unsupported capture rotation"),
            };
            context.VideoProcessorSetStreamRotation(
                &processor,
                0,
                rotation != D3D11_VIDEO_PROCESSOR_ROTATION_IDENTITY,
                rotation,
            );
            let colors: ID3D11VideoContext1 =
                context.cast().context("D3D11.1 screen color conversion")?;
            colors.VideoProcessorSetStreamColorSpace1(
                &processor,
                0,
                DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
            );
            colors.VideoProcessorSetOutputColorSpace1(
                &processor,
                DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
            );
            let output_type = video_type(&MFVideoFormat_NV12, output, config.target_fps)?;
            output_type.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
            let mut pointer = std::ptr::null_mut();
            MFCreateVideoSampleAllocatorEx(&IMFVideoSampleAllocatorEx::IID, &mut pointer)
                .context("NV12 sample allocator")?;
            ensure!(!pointer.is_null(), "NV12 sample allocator missing");
            let samples = VideoSamples(IMFVideoSampleAllocatorEx::from_raw(pointer));
            samples.0.SetDirectXManager(manager)?;
            let mut attributes = None;
            MFCreateAttributes(&mut attributes, 3)?;
            let attributes = attributes.context("NV12 allocator attributes missing")?;
            attributes.SetUINT32(&MF_SA_BUFFERS_PER_SAMPLE, 1)?;
            attributes.SetUINT32(&MF_SA_D3D11_USAGE, D3D11_USAGE_DEFAULT.0 as u32)?;
            attributes.SetUINT32(&MF_SA_D3D11_BINDFLAGS, D3D11_BIND_RENDER_TARGET.0 as u32)?;
            samples.0.InitializeSampleAllocatorEx(
                FRAME_QUEUE as u32,
                FRAME_QUEUE as u32,
                &attributes,
                &output_type,
            )?;
            let bytes = output.0 * output.1 * 3 / 2;
            let cpu = if software {
                Some(MFCreateMemoryBuffer(bytes)?)
            } else {
                None
            };
            Ok(Self {
                video,
                context,
                enumerator,
                processor,
                samples,
                cpu,
                bytes,
            })
        }
    }

    pub(super) fn convert(&mut self, frame: &RawFrame, fps: u32) -> Result<IMFSample> {
        unsafe {
            let target = self
                .samples
                .0
                .AllocateSample()
                .context("Allocate tracked NV12 GPU sample")?;
            let buffer = target.GetBufferByIndex(0)?;
            let dxgi: IMFDXGIBuffer = buffer.cast().context("NV12 DXGI sample buffer")?;
            let mut pointer = std::ptr::null_mut();
            dxgi.GetResource(&ID3D11Texture2D::IID, &mut pointer)?;
            ensure!(!pointer.is_null(), "NV12 texture missing");
            let texture = ID3D11Texture2D::from_raw(pointer);
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut desc);
            let subresource = dxgi.GetSubresourceIndex()?;
            let mips = desc.MipLevels.max(1);
            let slice = subresource / mips;
            let mip = subresource % mips;
            let output_desc = if desc.ArraySize > 1 {
                D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                    ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2DARRAY,
                    Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                        Texture2DArray: D3D11_TEX2D_ARRAY_VPOV {
                            MipSlice: mip,
                            FirstArraySlice: slice,
                            ArraySize: 1,
                        },
                    },
                }
            } else {
                D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                    ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                        Texture2D: D3D11_TEX2D_VPOV { MipSlice: mip },
                    },
                }
            };
            let input_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPIV {
                        MipSlice: 0,
                        ArraySlice: 0,
                    },
                },
            };
            let mut input_view = None;
            self.video
                .CreateVideoProcessorInputView(
                    &frame.slot.texture,
                    &self.enumerator,
                    &input_desc,
                    Some(&mut input_view),
                )
                .context("Create BGRA processor input view")?;
            let mut output_view = None;
            self.video
                .CreateVideoProcessorOutputView(
                    &texture,
                    &self.enumerator,
                    &output_desc,
                    Some(&mut output_view),
                )
                .with_context(|| {
                    format!(
                        "Create NV12 processor output view bind={:#x} array={} slice={}",
                        desc.BindFlags, desc.ArraySize, slice
                    )
                })?;
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: ManuallyDrop::new(input_view),
                ..Default::default()
            };
            let converted = self.context.VideoProcessorBlt(
                &self.processor,
                &output_view.context("NV12 output view missing")?,
                0,
                std::slice::from_ref(&stream),
            );
            ManuallyDrop::drop(&mut stream.pInputSurface);
            converted.context("D3D11 VideoProcessorBlt(BGRA to NV12)")?;
            target.SetSampleTime((frame.pts_us * 10) as i64)?;
            target.SetSampleDuration((10_000_000 / fps) as i64)?;
            if let Some(cpu) = &self.cpu {
                let pixels: IMF2DBuffer = buffer.cast()?;
                let mut pointer = std::ptr::null_mut();
                cpu.Lock(&mut pointer, None, None)?;
                struct Unlock<'a>(&'a IMFMediaBuffer);
                impl Drop for Unlock<'_> {
                    fn drop(&mut self) {
                        unsafe {
                            let _ = self.0.Unlock();
                        }
                    }
                }
                let _unlock = Unlock(cpu);
                pixels
                    .ContiguousCopyTo(std::slice::from_raw_parts_mut(pointer, self.bytes as usize))
                    .context("Software encoder NV12 readback")?;
                cpu.SetCurrentLength(self.bytes)?;
                let sample = MFCreateSample()?;
                sample.AddBuffer(cpu)?;
                sample.SetSampleTime((frame.pts_us * 10) as i64)?;
                sample.SetSampleDuration((10_000_000 / fps) as i64)?;
                Ok(sample)
            } else {
                Ok(target)
            }
        }
    }
}
