use smithay::backend::renderer::gles::{ffi, GlesError, GlesFrame, GlesTexture};
use smithay::backend::renderer::Texture as _;
use smithay::utils::{Buffer, Physical, Point, Rectangle};

/// Blit the `dst` region of the frame's current DRAW framebuffer into `into`.
///
/// Binds a temporary FBO with `into` as `COLOR_ATTACHMENT0`, disables the scissor test,
/// blits the `dst` region into `(0, 0, size)` of `into`, then restores the previous state
/// and deletes the temporary FBO.
pub fn capture_framebuffer_region(
    frame: &mut GlesFrame<'_, '_>,
    dst: Rectangle<i32, Physical>,
    into: &GlesTexture,
) -> Result<(), GlesError> {
    let size = into.size();
    let src = [
        dst.loc.x,
        dst.loc.y,
        dst.loc.x + dst.size.w,
        dst.loc.y + dst.size.h,
    ];
    blit(
        frame,
        into,
        ffi::LINEAR,
        [(src, [0, 0, size.w, size.h])].into_iter(),
    )
}

/// Blits from the first to the second of each pair of (x1, y1, x2, y2).
fn blit(
    frame: &mut GlesFrame<'_, '_>,
    into: &GlesTexture,
    filter: ffi::types::GLenum,
    rects: impl Iterator<Item = ([i32; 4], [i32; 4])>,
) -> Result<(), GlesError> {
    frame.with_context(|gl| unsafe {
        while gl.GetError() != ffi::NO_ERROR {}

        let mut current_fbo = 0i32;
        gl.GetIntegerv(ffi::DRAW_FRAMEBUFFER_BINDING, &mut current_fbo as *mut _);

        // BlitFramebuffer is affected by the scissor test, we don't want that.
        gl.Disable(ffi::SCISSOR_TEST);

        let mut fbo = 0;
        gl.GenFramebuffers(1, &mut fbo as *mut _);
        gl.BindFramebuffer(ffi::DRAW_FRAMEBUFFER, fbo);

        gl.FramebufferTexture2D(
            ffi::DRAW_FRAMEBUFFER,
            ffi::COLOR_ATTACHMENT0,
            ffi::TEXTURE_2D,
            into.tex_id(),
            0,
        );

        for (src, dst) in rects {
            gl.BlitFramebuffer(
                src[0],
                src[1],
                src[2],
                src[3],
                dst[0],
                dst[1],
                dst[2],
                dst[3],
                ffi::COLOR_BUFFER_BIT,
                filter,
            );
        }

        // Restore state set by GlesFrame that we just modified.
        gl.BindFramebuffer(ffi::DRAW_FRAMEBUFFER, current_fbo as u32);
        gl.Enable(ffi::SCISSOR_TEST);

        gl.DeleteFramebuffers(1, &mut fbo as *mut _);

        if gl.GetError() != ffi::NO_ERROR {
            Err(GlesError::BlitError)
        } else {
            Ok(())
        }
    })?
}

/// Blit only `rects`, in the coordinates of `into`, unscaled.
///
/// `origin` is where the top-left corner of `into` is in the frame's framebuffer.
pub fn capture_framebuffer_rects(
    frame: &mut GlesFrame<'_, '_>,
    origin: Point<i32, Physical>,
    into: &GlesTexture,
    rects: &[Rectangle<i32, Buffer>],
) -> Result<(), GlesError> {
    blit(
        frame,
        into,
        ffi::NEAREST,
        rects.iter().map(|rect| {
            let (x1, y1) = (rect.loc.x, rect.loc.y);
            let (x2, y2) = (x1 + rect.size.w, y1 + rect.size.h);
            let src = [origin.x + x1, origin.y + y1, origin.x + x2, origin.y + y2];
            (src, [x1, y1, x2, y2])
        }),
    )
}
