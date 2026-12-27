use encoding_rs::{Encoding, UTF_8_INIT};
use lazy_static::lazy_static;
use mime::Mime;
use pdk_ip_filter_lib::IpFilter;
use regex::Regex;
use reqwest::{
    Client, Response,
    dns::{Addrs, Name, Resolve},
    header::{self, CONTENT_TYPE},
    redirect,
};
use revolt_config::{config, report_internal_error};
use revolt_files::{
    create_thumbnail, decode_image, exceeds_decode_limits, image_size_vec, is_animated_vec,
    is_valid_image, video_size,
};
use revolt_models::v0::{Embed, Image, ImageSize, Video};
use revolt_result::{Error, ErrorType, Result, create_error};
use std::net::{IpAddr, SocketAddr};
use std::{
    io::{Cursor, Write},
    str::FromStr,
    time::Duration,
};
use url::{Host, Url};

use crate::specialty;

lazy_static! {
    /// Request client
    static ref CLIENT: Client = reqwest::Client::builder()
        .dns_resolver(CachedDnsResolver {})
        .timeout(Duration::from_secs(10)) // TODO config
        .connect_timeout(Duration::from_secs(5)) // TODO config
        .redirect(redirect::Policy::none())
        .build()
        .expect("reqwest Client");

    /// Spoof User Agent as Discord
    static ref RE_USER_AGENT_SPOOFING_AS_DISCORD: Regex = Regex::new(
        r"^(?:(?:old|new|www|sh|np|m)\.)?reddit\.com$|^(?:(?:www|m)\.)?(?:dd|kk|ee|uu|vx)instagram\.com$|klipy\.com"
    )
    .expect("valid regex");

    /// Regex for matching new Reddit URLs
    static ref RE_URL_NEW_REDDIT: Regex =
        Regex::new(r"^https?://(?:(?:new|www|sh|np|m)\.)?reddit\.com(?P<rest>/|\?|#|$)")
            .expect("valid regex");

    /// Regex for matching Reddit post URLs
    static ref RE_URL_REDDIT_POST: Regex = Regex::new(
        r"^https?://(?:(?:old|new|www|sh|np|m)\.)?reddit\.com(/(?:r|u|user)/[^/?#]+/comments/[^/?#]+(?:/[^?#]*)?)"
    )
    .expect("valid regex");

    /// Regex for matching twitter URLs (and fixers)
    static ref RE_URL_TWITTER: Regex = Regex::new("^(?:(?:https?:)?//)?(?:(?:www|mobile)\\.)?(?:(?:vx|fx)?twitter|(?:fixv|fixup|girlcock|stupidpenis|hotyurise)?x)\\.com/(?:[^/?#]+/){1,2}status/(\\d+)(?:/[^?#]*)?(?:\\?(?:[^#]*?&)?lang=([A-Za-z\\-]{2,10})(?:[&#]|$))?").expect("valid regex");

    /// Language segment in the path of fixer-style tweet links: `.../status/<id>/en`
    static ref RE_URL_TWITTER_PATH_LANG: Regex = Regex::new("^[^?#]*/status/\\d+/([a-z]{2}(?:-[A-Za-z]{2,4})?)/?(?:[?#]|$)").expect("valid regex");

    /// Regex for matching YouTube Shorts URLs
    pub static ref RE_URL_YOUTUBE_SHORTS: Regex = Regex::new("^(?:(?:https?:)?//)?(?:(?:www\\.)?youtube\\.com)/shorts/([a-zA-Z0-9_-]+)").expect("valid regex");

    /// Regex for matching YouTube URLs
    pub static ref RE_URL_YOUTUBE: Regex = Regex::new("^(?:(?:https?:)?//)?(?:(?:www|m)\\.)?(?:(?:youtube\\.com|youtu\\.be))(?:/(?:[\\w\\-]+\\?v=|embed/|v/|shorts/)?)([\\w\\-]+)(?:(?:&t|&start)=([\\d]+))?(?:\\S+)?$").unwrap();

    /// Url for YouTube oembed
    pub static ref OEMBED_URL: Url = Url::parse("https://www.youtube.com/oembed").unwrap();

    /// Url for Gifbox
    pub static ref RE_URL_GIFBOX: Regex =
    Regex::new(r"^https?://(?:www\.)?gifbox\.me/view/[\w-]+").expect("valid regex");

    /// Regex for matching Instagram post/reel/tv/share/stories URLs (and fixers)
    pub static ref RE_URL_INSTAGRAM: Regex = Regex::new(
        r"^https?://(?:(?:www|m)\.)?(?:(?:dd|kk|ee|uu|vx)?instagram)\.com/((?:[^/?#]+/)?(?:p|reels?|tv|share|stories)/[^?#]+)"
    )
    .expect("valid regex");

    /// Cache for proxy results
    static ref PROXY_CACHE: moka::future::Cache<String, Result<(String, Vec<u8>)>> = moka::future::Cache::builder()
        .weigher(|_key, value: &Result<(String, Vec<u8>)>| -> u32 {
            std::mem::size_of::<Result<(String, Vec<u8>)>>() as u32 + if let Ok((url, vec)) = value {
                url.len().try_into().unwrap_or(u32::MAX) +
                vec.len().try_into().unwrap_or(u32::MAX)
            } else {
                std::mem::size_of::<Error>() as u32
            }
        })
        // TODO config
        .max_capacity(512 * 1024 * 1024) // Cache up to 512MiB in memory
        .time_to_live(Duration::from_secs(60)) // For up to 1 minute
        .build();

    /// Cache for embed results
    static ref EMBED_CACHE: moka::future::Cache<String, Embed> = moka::future::Cache::builder()
        // TODO config
        .max_capacity(10_000) // Cache up to 10k embeds
        .time_to_live(Duration::from_secs(60)) // For up to 1 minute
        .build();

    static ref DNS_CACHE: moka::future::Cache<String, Vec<SocketAddr>> = moka::future::Cache::builder()
        .max_capacity(10_000)
        .time_to_idle(Duration::from_secs(30))
        .build();

    static ref IP_BLOCKLIST: IpFilter = IpFilter::block(&[
        "0.0.0.0/8",       // this network
        "10.0.0.0/8",      // private network (RFC 1918)
        "100.64.0.0/10",   // CGNAT (RFC 6598)
        "127.0.0.0/8",     // loopback
        "169.254.0.0/16",  // link-local
        "172.16.0.0/12",   // private network (RFC 1918)
        "192.0.0.0/24",    // IETF protocol assignments (RFC 6890)
        "192.0.2.0/24",    // documentation, TEST-NET-1 (RFC 5737)
        "192.88.99.0/24",  // 6to4 relay (RFC 7526)
        "192.168.0.0/16",  // private network (RFC 1918)
        "198.18.0.0/15",   // benchmarking (RFC 2544)
        "198.51.100.0/24", // documentation, TEST-NET-2 (RFC 5737)
        "203.0.113.0/24",  // documentation, TEST-NET-3 (RFC 5737)
        "224.0.0.0/4",     // multicast
        "240.0.0.0/4",     // reserved
        "::1",             // loopback
        "::/96",           // IPv4-compatible (RFC 4291)
        "64:ff9b::/96",    // NAT64 (RFC 6052)
        "64:ff9b:1::/48",  // local-use NAT64 (RFC 8215)
        "100::/64",        // discard (RFC 6666)
        "2001:db8::/32",   // documentation (RFC 3849)
        "2002::/16",       // 6to4 (RFC 3056)
        "fc00::/7",        // unique local (RFC 4193)
        "fe80::/10",       // link-local
        "ff00::/8",        // multicast
        ]
    ).unwrap();
}

#[derive(Clone)]
pub struct IPRequest {
    url: Url,
    ip: IpAddr,
    pub blocked: bool,
}

impl From<IPRequest> for Url {
    fn from(value: IPRequest) -> Self {
        let mut url = value.url.clone();
        url.set_host(Some(&value.ip.to_string()))
            .map(|_| url)
            .unwrap_or(value.url)
    }
}

struct CachedDnsResolver {}

impl reqwest::dns::Resolve for CachedDnsResolver {
    fn resolve(&self, name: Name) -> reqwest::dns::Resolving {
        Box::pin(async move {
            {
                if let Some(addrs) = DNS_CACHE.get(&name.as_str().to_string()).await {
                    let resp: Addrs = Box::new(addrs.clone().into_iter());
                    return Ok(resp);
                }
            }

            let mut lookup = name.as_str().to_string();
            if !lookup.contains(":") {
                lookup += ":0";
            }

            let fallback: Vec<SocketAddr> = tokio::net::lookup_host(&lookup)
                .await
                .map_err(|e| -> Box<dyn std::error::Error + Send + Sync> { Box::new(e) })?
                .collect();

            {
                DNS_CACHE
                    .insert(name.as_str().to_string().clone(), fallback.clone())
                    .await;
                let addrs: Addrs = Box::new(fallback.clone().into_iter());
                Ok(addrs)
            }
        })
    }
}

/// Maximum size of a remote image we are willing to download
///
/// Images larger than this are almost always beyond the decode limits anyway
const MAX_IMAGE_BYTES: usize = 50 * 1024 * 1024;

/// Maximum size of a remote text/HTML/JSON response we are willing to download
pub(crate) const MAX_TEXT_BYTES: usize = 5 * 1024 * 1024;

/// Read a response body into memory, failing if it is larger than `limit` bytes
pub(crate) async fn read_body_limited(mut response: Response, limit: usize) -> Result<Vec<u8>> {
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err(create_error!(PayloadTooLarge));
    }

    let mut buf = Vec::new();
    while let Some(chunk) = report_internal_error!(response.chunk().await)? {
        if buf.len() + chunk.len() > limit {
            return Err(create_error!(PayloadTooLarge));
        }

        buf.extend_from_slice(&chunk);
    }

    Ok(buf)
}

/// Information about a successful request
pub struct Request {
    pub response: Response,
    pub mime: Mime,
}

impl Request {
    /// Proxy a given URL
    pub async fn proxy_file(url: &str) -> Result<(String, Vec<u8>)> {
        if let Some(hit) = PROXY_CACHE.get(url).await {
            hit
        } else {
            let Request { response, mime } = Request::new_from_str(url).await?;

            if matches!(mime.type_(), mime::IMAGE | mime::VIDEO) {
                let bytes = if matches!(mime.type_(), mime::IMAGE) {
                    read_body_limited(response, MAX_IMAGE_BYTES).await
                } else {
                    report_internal_error!(response.bytes().await).map(|bytes| bytes.to_vec())
                };

                let result = match bytes {
                    Ok(bytes) => {
                        if matches!(mime.type_(), mime::IMAGE) {
                            let reader = &mut Cursor::new(&bytes);
                            let is_gif = matches!(mime.subtype(), mime::GIF);
                            let animated =
                                is_animated_vec(&bytes, mime.essence_str()).unwrap_or(false);

                            if animated || is_gif {
                                // Animated images (GIF, APNG, animated WebP) and GIFs are passed through
                                if is_valid_image(reader, mime.essence_str()) {
                                    Ok((mime.essence_str().to_owned(), bytes))
                                } else {
                                    Err(create_error!(FileTypeNotAllowed))
                                }
                            } else {
                                Ok((
                                    "image/webp".to_owned(),
                                    create_thumbnail(
                                        decode_image(reader, mime.as_ref())?,
                                        "attachments",
                                    )
                                    .await,
                                ))
                            }
                        } else {
                            let mut file = report_internal_error!(tempfile::NamedTempFile::new())?;
                            report_internal_error!(file.write_all(&bytes))?;

                            if video_size(&file).is_some() {
                                Ok((mime.to_string(), bytes))
                            } else {
                                Err(create_error!(FileTypeNotAllowed))
                            }
                        }
                    }
                    Err(err) => Err(err),
                };

                PROXY_CACHE.insert(url.to_owned(), result.clone()).await;
                result
            } else {
                Err(create_error!(FileTypeNotAllowed))
            }
        }
    }

    /// Fetch metadata for an image
    pub async fn fetch_image_metadata(
        url: &str,
        request: Option<Request>,
        size: ImageSize,
    ) -> Result<Option<Image>> {
        // The cached embed may have been generated with a different size
        if let Some(Embed::Image(img)) = EMBED_CACHE.get(url).await {
            Ok(Some(Image { size, ..img }))
        } else {
            let request = if let Some(request) = request {
                request
            } else {
                let request = Request::new_from_str(url).await?;
                if matches!(request.mime.type_(), mime::IMAGE) {
                    request
                } else {
                    return Err(create_error!(FileTypeNotAllowed));
                }
            };

            let bytes = read_body_limited(request.response, MAX_IMAGE_BYTES).await?;
            let mime = request.mime.essence_str();

            if let Some((width, height)) = image_size_vec(&bytes, mime) {
                // Don't advertise an image that we would refuse to proxy
                if mime != "image/svg+xml" && exceeds_decode_limits(width as u64, height as u64) {
                    return Ok(None);
                }

                Ok(Some(Image {
                    url: url.to_owned(),
                    width,
                    height,
                    size,
                    animated: is_animated_vec(&bytes, mime).unwrap_or(false),
                }))
            } else {
                Ok(None)
            }
        }
    }

    /// Fetch metadata for an video
    pub async fn fetch_video_metadata(
        url: &str,
        request: Option<Request>,
    ) -> Result<Option<Video>> {
        if let Some(hit) = EMBED_CACHE.get(url).await {
            match hit {
                Embed::Video(vid) => Ok(Some(vid)),
                _ => Ok(None),
            }
        } else {
            let response = if let Some(Request { response, .. }) = request {
                response
            } else {
                let Request { response, mime } = Request::new_from_str(url).await?;
                if matches!(mime.type_(), mime::VIDEO) {
                    response
                } else {
                    return Err(create_error!(FileTypeNotAllowed));
                }
            };

            let mut file = report_internal_error!(tempfile::NamedTempFile::new())?;
            report_internal_error!(
                file.write_all(&report_internal_error!(response.bytes().await)?)
            )?;

            if let Some((width, height)) = video_size(&file) {
                Ok(Some(Video {
                    url: url.to_owned(),
                    width: width as usize,
                    height: height as usize,
                }))
            } else {
                Ok(None)
            }
        }
    }

    /// Generate embed for a given URL
    pub async fn generate_embed(mut url: String) -> Result<Embed> {
        // Re-map Youtube Shorts to regular Youtube links
        if let Some(captures) = RE_URL_YOUTUBE_SHORTS.captures(&url) {
            if let Some(video_id) = captures.get(1) {
                url = format!("https://youtube.com/watch?v={}", video_id.as_str());
            }
        }

        // Generate the actual embed
        if let Some(hit) = EMBED_CACHE.get(&url).await {
            Ok(hit)
        } else if RE_URL_YOUTUBE.is_match(&url) {
            let mut yt_url = OEMBED_URL.clone();
            yt_url.set_query(Some(&format!("url={url}")));

            let request = Request::new(yt_url).await?;
            let embed = specialty::SpecialtySitesGenerator::youtube(&url, request).await?;

            EMBED_CACHE.insert(url.to_owned(), embed.clone()).await;

            Ok(embed)
        } else if let Some(match_) = RE_URL_TWITTER.captures(&url) {
            let id = &match_[1];
            let lang = match_
                .get(2)
                .map(|e| e.as_str().to_string())
                .or_else(|| {
                    RE_URL_TWITTER_PATH_LANG
                        .captures(&url)
                        .map(|c| c[1].to_string())
                });
            let embed = specialty::SpecialtySitesGenerator::twitter(id, lang).await?;

            EMBED_CACHE.insert(url.to_owned(), embed.clone()).await;

            Ok(embed)
        } else if RE_URL_GIFBOX.is_match(&url) {
            let embed = specialty::SpecialtySitesGenerator::gifbox(&url).await?;

            EMBED_CACHE.insert(url.to_owned(), embed.clone()).await;

            Ok(embed)
        } else {
            let is_new_reddit = RE_URL_NEW_REDDIT.is_match(&url);
            if is_new_reddit {
                let parsed = Url::parse(&url).map_err(|_| create_error!(ProxyError))?;
                if Request::url_is_blacklisted(&parsed).await?.blocked {
                    return Err(create_error!(InvalidOperation));
                }
            }

            if let Some(captures) = RE_URL_REDDIT_POST.captures(&url) {
                match specialty::SpecialtySitesGenerator::reddit(&url, &captures[1]).await {
                    Ok(embed) if !matches!(embed, Embed::None) => {
                        EMBED_CACHE.insert(url.to_owned(), embed.clone()).await;
                        return Ok(embed);
                    }
                    Ok(_) => {}
                    Err(err) => {
                        tracing::debug!(?err, %url, "Reddit JSON embed failed, falling back to direct fetch");
                    }
                }
            }

            if is_new_reddit {
                let old_reddit_url = RE_URL_NEW_REDDIT
                    .replace(&url, "https://old.reddit.com$rest")
                    .to_string();

                match Request::fetch_old_reddit_embed(&url, &old_reddit_url).await {
                    Ok(embed) if !matches!(embed, Embed::None) => {
                        EMBED_CACHE.insert(url.to_owned(), embed.clone()).await;
                        return Ok(embed);
                    }
                    Ok(_) => {
                        tracing::debug!(%url, "old.reddit.com returned empty embed, falling back to original URL");
                    }
                    Err(err) => {
                        tracing::debug!(?err, %url, "old.reddit.com embed failed, falling back to original URL");
                    }
                }
            }

            let direct_result = Request::fetch_direct_embed(&url).await;
            let embed = match direct_result {
                Ok(embed) if !needs_instagram_fallback(&url, &embed) => embed,
                Err(err @ Error {
                    error_type: ErrorType::InvalidOperation,
                    ..
                }) => return Err(err),
                direct_result => {
                    if let Some(fallback) = try_instagram_proxy_fallback(&url).await {
                        fallback
                    } else {
                        direct_result?
                    }
                }
            };

            EMBED_CACHE.insert(url.to_owned(), embed.clone()).await;
            Ok(embed)
        }
    }

    /// Fetch and parse an embed directly from a URL
    async fn fetch_direct_embed(url: &str) -> Result<Embed> {
        let request = Request::new_from_str(url).await?;
        Request::parse_direct_embed(url, request).await
    }

    /// Fetch an embed from old.reddit.com, rejecting login-wall redirects and restoring the original URL
    async fn fetch_old_reddit_embed(original_url: &str, old_reddit_url: &str) -> Result<Embed> {
        let request = Request::new_from_str(old_reddit_url).await?;
        if is_reddit_login_redirect(old_reddit_url, request.response.url()) {
            return Err(create_error!(ProxyError));
        }

        let mut embed = Request::parse_direct_embed(old_reddit_url, request).await?;
        restore_reddit_embed_urls(&mut embed, original_url);
        Ok(embed)
    }

    /// Parse an embed from an already-completed HTTP request
    async fn parse_direct_embed(url: &str, request: Request) -> Result<Embed> {
        let embed = match (request.mime.type_(), request.mime.subtype()) {
            (_, mime::HTML) => {
                let content_type = request
                    .response
                    .headers()
                    .get(header::CONTENT_TYPE)
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.parse::<Mime>().ok());

                let encoding_name = content_type
                    .as_ref()
                    .and_then(|mime| mime.get_param("charset").map(|charset| charset.as_str()))
                    .unwrap_or("utf-8");

                let encoding =
                    Encoding::for_label(encoding_name.as_bytes()).unwrap_or(&UTF_8_INIT);

                let bytes = report_internal_error!(request.response.bytes().await)?;
                let (text, _, _) = encoding.decode(&bytes);

                crate::website_embed::create_website_embed(url, &text)
                    .await
                    .map(Embed::Website)
                    .unwrap_or_default()
            }
            (mime::IMAGE, _) => {
                Request::fetch_image_metadata(url, Some(request), ImageSize::Large)
                    .await
                    .map(|res| res.map(Embed::Image).unwrap_or_default())
                    .unwrap_or_default()
            }
            (mime::VIDEO, _) => Request::fetch_video_metadata(url, Some(request))
                .await
                .map(|res| res.map(Embed::Video).unwrap_or_default())
                .unwrap_or_default(),
            _ => Embed::None,
        };

        Ok(embed)
    }

    /// Send a new request to a service
    pub async fn new(url: Url) -> Result<Request> {
        let mut url = url;

        let mut blocker = Request::url_is_blacklisted(&url).await?;

        if blocker.blocked {
            return Err(create_error!(InvalidOperation));
        }

        let instagram_proxy_hosts: Vec<String> = config()
            .await
            .january
            .instagram_embed_proxies
            .iter()
            .filter_map(|proxy| Url::parse(proxy.trim()).ok())
            .filter_map(|u| u.host_str().map(str::to_owned))
            .collect();

        let mut redirect_count = 0;

        loop {
            let url_host_str = url.host_str().ok_or(create_error!(ProxyError))?;
            let spoof_discord = RE_USER_AGENT_SPOOFING_AS_DISCORD.is_match(url_host_str)
                || instagram_proxy_hosts
                    .iter()
                    .any(|host| host.eq_ignore_ascii_case(url_host_str));

            let response = CLIENT
                .get(url.clone())
                .header(
                    "User-Agent",
                    if spoof_discord {
                        "Mozilla/5.0 (compatible; Discordbot/2.0; +https://discordapp.com)"
                    } else {
                        "Mozilla/5.0 (compatible; January/2.0; +https://github.com/stoatchat/stoatchat)"
                    },
                )
                .header("Accept-Language", "en-US,en;q=0.5")
                .send()
                .await
                .map_err(|_| create_error!(ProxyError))?;

            if response.status().is_redirection() {
                redirect_count += 1;

                if redirect_count > 5 {
                    return Err(create_error!(ProxyError));
                }
                if let Some(location) = response.headers().get("location") {
                    let location = location.to_str().map_err(|_| create_error!(ProxyError))?;
                    url = url.join(location).map_err(|_| create_error!(ProxyError))?;

                    if !matches!(url.scheme(), "http" | "https") {
                        return Err(create_error!(InvalidOperation));
                    }

                    blocker = Request::url_is_blacklisted(&url).await?;

                    if blocker.blocked {
                        return Err(create_error!(InvalidOperation));
                    }

                    continue;
                } else {
                    return Err(create_error!(ProxyError));
                }
            }

            if !response.status().is_success() {
                tracing::error!("{:?}", response);
                return Err(create_error!(ProxyError));
            }

            let content_type = response
                .headers()
                .get(CONTENT_TYPE)
                .ok_or(create_error!(ProxyError))?
                .to_str()
                .map_err(|_| create_error!(ProxyError))?;

            let mime: mime::Mime = content_type
                .parse()
                .map_err(|_| create_error!(ProxyError))?;

            return Ok(Request { response, mime });
        }
    }

    pub async fn new_from_str(url: &str) -> Result<Request> {
        let proper_url = Url::parse(url).map_err(|_| create_error!(ProxyError))?;
        Request::new(proper_url).await
    }

    /// Check if something exists
    pub async fn exists(url: Url) -> bool {
        if let Ok(response) = CLIENT.head(url).send().await {
            response.status().is_success()
        } else {
            false
        }
    }

    pub async fn exists_from_str(url: &str) -> Result<bool> {
        let proper_url = Url::parse(url).map_err(|_| create_error!(ProxyError))?;
        Ok(Request::exists(proper_url).await)
    }

    pub async fn url_is_blacklisted(url: &Url) -> Result<IPRequest> {
        let mut resolved_address: Option<IpAddr> = None;

        if let Some(host) = url.host() {
            match host {
                Host::Ipv4(ipv4) => {
                    if !IP_BLOCKLIST.is_allowed(&ipv4.to_string()) {
                        return Err(create_error!(InvalidOperation));
                    }
                    resolved_address = Some(ipv4.into());
                }
                Host::Ipv6(ipv6) => {
                    let string = ipv6.to_string();
                    if string.contains("::ffff:") || !IP_BLOCKLIST.is_allowed(&string) {
                        return Err(create_error!(InvalidOperation));
                    }
                    resolved_address = Some(ipv6.into());
                }
                Host::Domain(domain) => {
                    let domain = domain.to_string();

                    let config = config().await;

                    // First step: TLDs and blocked domains
                    if !domain.contains(".") // lazily block TLDs
                        || config.january.blocked_domains.iter().any(|x| x == &domain)
                    {
                        return Err(create_error!(InvalidOperation));
                    }

                    // Second step: resolve the IP and check the blocklist
                    let resolver = CachedDnsResolver {};
                    if let Ok(resolved_ips) = resolver
                        .resolve(
                            Name::from_str(&domain)
                                .map_err(|_| create_error!(ProxyError))
                                .unwrap(),
                        )
                        .await
                    {
                        for resolved in resolved_ips {
                            resolved_address = Some(resolved.ip()); // last resolved ip will be the one we hit as a consequence of this for loop.
                            let resolved_string = resolved_address.unwrap().to_string();
                            if !IP_BLOCKLIST.is_allowed(&resolved_string)
                                || resolved_string.contains("::ffff:")
                            {
                                return Err(create_error!(InvalidOperation));
                            }
                        }
                    } else {
                        return Err(create_error!(ProxyError));
                    }
                }
            }
        } else {
            return Err(create_error!(ProxyError));
        };

        if resolved_address.is_none() {
            return Err(create_error!(InvalidOperation));
        }

        Ok(IPRequest {
            url: url.clone(),
            ip: resolved_address.unwrap(),
            blocked: false,
        })
    }
}

/// Whether an embed contains usable image or video media
fn has_embed_media(embed: &Embed) -> bool {
    matches!(
        embed,
        Embed::Website(meta) if meta.image.is_some() || meta.video.is_some()
    )
}

/// Whether a direct Instagram embed result is empty/unusable and should fall back to a proxy
fn needs_instagram_fallback(url: &str, embed: &Embed) -> bool {
    if !RE_URL_INSTAGRAM.is_match(url) {
        return false;
    }

    match embed {
        Embed::None => true,
        Embed::Website(_) => !has_embed_media(embed),
        _ => false,
    }
}

/// Try generating an Instagram embed via the configured fallback proxies in order
async fn try_instagram_proxy_fallback(url: &str) -> Option<Embed> {
    let captures = RE_URL_INSTAGRAM.captures(url)?;
    let proxies = config().await.january.instagram_embed_proxies.clone();
    if proxies.is_empty() {
        return None;
    }

    let parsed_url = Url::parse(url).ok();
    let path = &captures[1];
    let mut best_fallback: Option<Embed> = None;

    for proxy_base in proxies {
        let proxy_base = proxy_base.trim();
        if proxy_base.is_empty() {
            continue;
        }

        // Avoid hitting the same proxy host twice if the user already linked a proxy URL
        if let (Some(parsed_url), Ok(parsed_proxy)) = (&parsed_url, Url::parse(proxy_base))
            && let (Some(url_host), Some(proxy_host)) =
                (parsed_url.host_str(), parsed_proxy.host_str())
            && url_host
                .trim_start_matches("www.")
                .eq_ignore_ascii_case(proxy_host.trim_start_matches("www."))
        {
            continue;
        }

        match specialty::SpecialtySitesGenerator::instagram(url, path, proxy_base).await {
            Ok(embed) if has_embed_media(&embed) => return Some(embed),
            Ok(embed) if !matches!(embed, Embed::None) => {
                tracing::debug!(
                    %url,
                    %proxy_base,
                    "Instagram proxy returned embed without media, trying next proxy"
                );
                if best_fallback.is_none() {
                    best_fallback = Some(embed);
                }
            }
            Ok(_) => {
                tracing::debug!(%url, %proxy_base, "Instagram proxy returned empty embed");
            }
            Err(err) => {
                tracing::debug!(?err, %url, %proxy_base, "Instagram proxy fallback failed");
            }
        }
    }

    best_fallback
}

fn is_login_path(path: &str) -> bool {
    let normalized = path.trim_end_matches('/');
    normalized.eq_ignore_ascii_case("/login") || normalized.eq_ignore_ascii_case("/register")
}

/// Whether fetching a Reddit URL redirected to a login/registration wall
fn is_reddit_login_redirect(requested_url: &str, final_url: &Url) -> bool {
    let requested_is_login = Url::parse(requested_url)
        .ok()
        .is_some_and(|u| is_login_path(u.path()));
    !requested_is_login && is_login_path(final_url.path())
}

/// Restore user-facing URLs on an embed fetched via old.reddit.com so clicking it doesn't hit the login wall
fn restore_reddit_embed_urls(embed: &mut Embed, original_url: &str) {
    if let Embed::Website(meta) = embed {
        meta.original_url = Some(original_url.to_owned());
        if meta.url.as_deref().is_none_or(|u| {
            Url::parse(u)
                .ok()
                .and_then(|parsed| {
                    parsed
                        .host_str()
                        .map(|h| h.eq_ignore_ascii_case("old.reddit.com"))
                })
                .unwrap_or(true)
        }) {
            meta.url = Some(original_url.to_owned());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use revolt_models::v0::WebsiteMetadata;

    fn empty_website_metadata() -> WebsiteMetadata {
        WebsiteMetadata {
            url: None,
            original_url: None,
            special: None,
            title: None,
            description: None,
            image: None,
            video: None,
            site_name: None,
            icon_url: None,
            colour: None,
        }
    }

    #[test]
    fn detects_reddit_login_redirect() {
        let login_url = Url::parse("https://old.reddit.com/login/?reason=lor2&dest=foo").unwrap();
        assert!(is_reddit_login_redirect(
            "https://old.reddit.com/r/rust/",
            &login_url
        ));

        let post_url = Url::parse("https://old.reddit.com/r/rust/comments/abc/title/").unwrap();
        assert!(!is_reddit_login_redirect(
            "https://old.reddit.com/r/rust/comments/abc/",
            &post_url
        ));

        assert!(!is_reddit_login_redirect(
            "https://old.reddit.com/login/",
            &login_url
        ));
    }

    #[test]
    fn restores_old_reddit_embed_urls_to_original() {
        let mut embed = Embed::Website(WebsiteMetadata {
            url: Some("https://old.reddit.com/r/rust/".to_string()),
            original_url: Some("https://old.reddit.com/r/rust/".to_string()),
            ..empty_website_metadata()
        });

        restore_reddit_embed_urls(&mut embed, "https://www.reddit.com/r/rust/");

        match embed {
            Embed::Website(meta) => {
                assert_eq!(meta.url.as_deref(), Some("https://www.reddit.com/r/rust/"));
                assert_eq!(
                    meta.original_url.as_deref(),
                    Some("https://www.reddit.com/r/rust/")
                );
            }
            _ => panic!("expected website embed"),
        }
    }

    #[test]
    fn preserves_canonical_www_reddit_url_when_restoring() {
        let mut embed = Embed::Website(WebsiteMetadata {
            url: Some("https://www.reddit.com/r/rust/comments/abc/slug/".to_string()),
            original_url: Some("https://old.reddit.com/r/rust/comments/abc/".to_string()),
            ..empty_website_metadata()
        });

        restore_reddit_embed_urls(&mut embed, "https://reddit.com/r/rust/comments/abc/");

        match embed {
            Embed::Website(meta) => {
                assert_eq!(
                    meta.url.as_deref(),
                    Some("https://www.reddit.com/r/rust/comments/abc/slug/")
                );
                assert_eq!(
                    meta.original_url.as_deref(),
                    Some("https://reddit.com/r/rust/comments/abc/")
                );
            }
            _ => panic!("expected website embed"),
        }
    }

    #[test]
    fn checks_embed_media_for_instagram_fallback() {
        let url = "https://www.instagram.com/p/BsOGulcndj-/";
        let no_media = Embed::Website(WebsiteMetadata {
            title: Some("Instagram".to_string()),
            ..empty_website_metadata()
        });
        let with_image = Embed::Website(WebsiteMetadata {
            image: Some(Image {
                url: "https://example.com/a.jpg".to_string(),
                width: 100,
                height: 100,
                size: ImageSize::Large,
                animated: false,
            }),
            ..empty_website_metadata()
        });

        assert!(needs_instagram_fallback(url, &Embed::None));
        assert!(needs_instagram_fallback(url, &no_media));
        assert!(!needs_instagram_fallback(url, &with_image));
        assert!(!has_embed_media(&no_media));
        assert!(has_embed_media(&with_image));
    }
}
