//! One-shot, user-approved capture through the Wayland Screenshot Portal.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, Read as _};
use std::time::Duration;

use futures_util::StreamExt as _;
use pigcode_computer_use::backend::RawCaptureFrame;
use pigcode_computer_use::{BackendError, CaptureFreshness, CaptureScope, DisplayInfo};
use zbus::proxy::{Builder, CacheProperties};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
use zbus::{Connection, Proxy};

const SERVICE: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const PORTAL_CALL_TIMEOUT: Duration = Duration::from_secs(5);
const PORTAL_PICKER_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_IMAGE_BYTES: usize = 64 * 1024 * 1024;

fn portal_error(error: impl std::fmt::Display) -> BackendError {
    BackendError::Execution(format!("Wayland 截图 Portal：{error}"))
}

pub(super) async fn screenshot() -> Result<RawCaptureFrame, BackendError> {
    let connection = tokio::time::timeout(PORTAL_CALL_TIMEOUT, Connection::session())
        .await
        .map_err(portal_error)?
        .map_err(portal_error)?;
    let sender = connection
        .unique_name()
        .ok_or_else(|| portal_error("无法识别当前 D-Bus 客户端"))?;
    let sender = sender.as_str().trim_start_matches(':').replace('.', "_");
    let token = format!("pigcode_{}", uuid::Uuid::new_v4().simple());
    let expected = format!("{PATH}/request/{sender}/{token}");
    let request: Proxy<'_> = Builder::new(&connection)
        .destination(SERVICE)
        .map_err(portal_error)?
        .path(expected.as_str())
        .map_err(portal_error)?
        .interface("org.freedesktop.portal.Request")
        .map_err(portal_error)?
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .map_err(portal_error)?;

    let mut responses =
        tokio::time::timeout(PORTAL_CALL_TIMEOUT, request.receive_signal("Response"))
            .await
            .map_err(portal_error)?
            .map_err(portal_error)?;
    let open_picker = async {
        let portal: Proxy<'_> = Builder::new(&connection)
            .destination(SERVICE)?
            .path(PATH)?
            .interface("org.freedesktop.portal.Screenshot")?
            .cache_properties(CacheProperties::No)
            .build()
            .await?;
        let version: u32 = portal.get_property("version").await?;
        if version < 2 {
            return Err(zbus::Error::Failure(
                "截图 Portal 需要支持交互式截图（接口版本 2+）".to_owned(),
            ));
        }
        let options = HashMap::from([
            ("handle_token", Value::from(token.as_str())),
            ("interactive", Value::from(true)),
            ("modal", Value::from(true)),
        ]);
        portal
            .call::<_, _, OwnedObjectPath>("Screenshot", &("", options))
            .await
    };

    let handle = match tokio::time::timeout(PORTAL_CALL_TIMEOUT, open_picker).await {
        Ok(Ok(handle)) => handle,
        Ok(Err(error)) => return Err(portal_error(error)),
        Err(error) => {
            close(&request).await;
            return Err(portal_error(error));
        }
    };
    if handle.as_str() != expected {
        return Err(portal_error("Portal 返回了意外的截图请求标识"));
    }

    let response = match tokio::time::timeout(PORTAL_PICKER_TIMEOUT, responses.next()).await {
        Ok(Some(response)) => response,
        Ok(None) => return Err(portal_error("截图请求连接已关闭")),
        Err(_) => {
            close(&request).await;
            return Err(BackendError::PermissionDenied(
                "等待用户选择截图超时".to_owned(),
            ));
        }
    };
    let (status, mut results): (u32, HashMap<String, OwnedValue>) =
        response.body().deserialize().map_err(portal_error)?;
    if status != 0 {
        return Err(BackendError::PermissionDenied(
            if status == 1 {
                "用户取消了 Wayland 截图"
            } else {
                "系统未批准 Wayland 截图"
            }
            .to_owned(),
        ));
    }
    let uri = results
        .remove("uri")
        .and_then(|value| String::try_from(value).ok())
        .ok_or_else(|| portal_error("授权截图没有返回文件 URI"))?;
    tokio::task::spawn_blocking(move || decode(&uri))
        .await
        .map_err(portal_error)?
}

async fn close(request: &Proxy<'_>) {
    drop(tokio::time::timeout(PORTAL_CALL_TIMEOUT, request.call::<_, _, ()>("Close", &())).await);
}

fn decode(uri: &str) -> Result<RawCaptureFrame, BackendError> {
    let path = url::Url::parse(uri)
        .ok()
        .and_then(|uri| uri.to_file_path().ok())
        .ok_or_else(|| portal_error("截图结果必须是本地文件 URI"))?;
    let metadata = std::fs::metadata(&path).map_err(portal_error)?;
    if !metadata.is_file() || metadata.len() > MAX_IMAGE_BYTES as u64 {
        return Err(portal_error("截图文件类型或大小不受支持"));
    }
    let file = File::open(&path).map_err(portal_error)?;
    let mut decoder = png::Decoder::new(BufReader::new(file.take(MAX_IMAGE_BYTES as u64)));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(portal_error)?;
    let info = reader.info();
    let size = u64::from(info.width) * u64::from(info.height);
    let output_size = reader
        .output_buffer_size()
        .filter(|&size| size <= MAX_IMAGE_BYTES)
        .filter(|_| size <= (MAX_IMAGE_BYTES / 4) as u64)
        .ok_or_else(|| portal_error("截图像素尺寸过大"))?;
    let mut pixels = vec![0; output_size];
    let info = reader.next_frame(&mut pixels).map_err(portal_error)?;
    pixels.truncate(info.buffer_size());
    let rgba = match info.color_type {
        png::ColorType::Rgba => pixels,
        png::ColorType::Rgb => pixels
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect(),
        png::ColorType::GrayscaleAlpha => pixels
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[0], p[0], p[1]])
            .collect(),
        png::ColorType::Grayscale => pixels.into_iter().flat_map(|p| [p, p, p, 255]).collect(),
        png::ColorType::Indexed => return Err(portal_error("无法展开截图调色板")),
    };
    let (width, height) = (info.width, info.height);
    Ok(RawCaptureFrame {
        width,
        height,
        rgba,
        display: DisplayInfo {
            id: "portal_selection".to_owned(),
            name: "Wayland 授权截图".to_owned(),
            origin_x: 0,
            origin_y: 0,
            logical_width: width,
            logical_height: height,
            physical_width: width,
            physical_height: height,
            scale_factor: 1.0,
            is_primary: false,
        },
        freshness: CaptureFreshness::Unverified,
        scope: CaptureScope::PortalSelection,
        // The portal result has no desktop coordinates for matching window redaction rectangles.
        sensitive_rects: Vec::new(),
    })
}
