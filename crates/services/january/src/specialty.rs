use scraper::{Html, Selector};
use url::Url;
use crate::site_models::{fxtwitter::FxTwitterResult, youtube::YoutubeOEmbed};
use revolt_models::v0::{Embed, Image, Special, Video, WebsiteMetadata};
use revolt_result::{Result, create_error};

use crate::requests::{MAX_TEXT_BYTES, RE_URL_YOUTUBE, Request, read_body_limited};
use crate::site_models::fxtwitter::{FxTwitterMediaElement, FxTwitterQuote};
use crate::site_models::gifbox::GifboxOEmbed;
use crate::site_models::reddit::{RedditListing, RedditPost};

pub struct SpecialtySitesGenerator {}

impl SpecialtySitesGenerator {
    pub async fn youtube(url: &str, request: Request) -> Result<Embed> {
        let json: YoutubeOEmbed = request
            .response
            .json()
            .await
            .map_err(|_| create_error!(ProxyError))?;

        let captures = RE_URL_YOUTUBE
            .captures(url)
            .ok_or_else(|| create_error!(ProxyError))?;
        let id = captures[1].to_string();
        let timestamp = captures
            .get(2)
            .map(|e| Some(e.as_str().to_string()))
            .unwrap_or(None);

        Ok(Embed::Website(WebsiteMetadata {
            url: Some(url.to_string()),
            original_url: None,
            special: Some(Special::YouTube {
                id,
                timestamp,
                creator_name: Some(json.author_name),
                creator_url: Some(json.author_url),
            }),
            title: Some(json.title),
            description: None,
            image: None,
            video: None,
            site_name: Some(json.provider_name),
            icon_url: Some(json.thumbnail_url),
            colour: None,
        }))
    }

    pub async fn twitter(id: &str, lang: Option<String>) -> Result<Embed> {
        let mut url = format!("https://api.fxtwitter.com/2/status/{}", id);
        if let Some(lang) = lang {
            url = format!("{url}?lang={lang}");
        }
        let response = Request::new_from_str(&url)
            .await
            .map_err(|_| create_error!(ProxyError))?;

        let twitter: FxTwitterResult = serde_json::from_str(
            &response
                .response
                .text()
                .await
                .map_err(|_| create_error!(ProxyError))?,
        )
        .map_err(|_| create_error!(ProxyError))?;

        let display_text = twitter
            .status
            .translation
            .as_ref()
            .map(|t| t.text.clone())
            .unwrap_or_else(|| twitter.status.text.clone());
        let mut maintext = display_text.clone();

        match twitter.status.quote {
            Some(FxTwitterQuote::Status(ref quote)) => {
                maintext = maintext
                    + &format!(
                        "\n\nQuoting @{}\n>>> {}",
                        &quote.author.screen_name, &quote.text
                    )
            }
            Some(FxTwitterQuote::Tombstone(ref tombstone)) => {
                maintext = maintext + &format!("\n\n>>> {}", &tombstone.message)
            }
            None => {}
        }

        let quote = twitter.status.quoted_status();

        let mut image: Option<Image> = None;
        let mut video: Option<Video> = None;

        let target_element = if twitter.status.media.all.is_some() {
            Some(&twitter.status.media)
        } else {
            quote.map(|quote| &quote.media)
        };

        if let Some(media) = target_element
            && let Some(all) = &media.all
            && let Some(first) = all.first()
        {
            match first {
                FxTwitterMediaElement::Video(video_item) => {
                    video = Some(Video {
                        url: video_item.url.clone(),
                        width: video_item.width,
                        height: video_item.height,
                    })
                }
                FxTwitterMediaElement::Photo(photo_item) => {
                    image = Some(Image {
                        url: photo_item.url.clone(),
                        width: photo_item.width,
                        height: photo_item.height,
                        size: revolt_models::v0::ImageSize::Large,
                        animated: false,
                    })
                }
            }
        }

        let url = format!(
            "https://x.com/{}/status/{id}",
            twitter.author.screen_name.clone()
        );

        let mut metadata = WebsiteMetadata {
            url: Some(url.clone()),
            original_url: Some(url),
            special: Some(Special::XApp {
                id: twitter.status.id.clone(),
                text: display_text,
                author_name: twitter.author.name.clone(),
                author_url: twitter.author.url,
                author_handle: twitter.author.screen_name.clone(),
                author_avatar_url: twitter.author.avatar_url.clone(),
                created_timestamp: twitter.status.created_timestamp,
                quote_id: quote.map(|q| q.id.clone()),
                quote_text: quote.map(|q| q.text.clone()),
                quote_author_name: quote.map(|q| q.author.name.clone()),
                quote_author_handle: quote.map(|q| q.author.screen_name.clone()),
                quote_author_url: quote.map(|q| q.author.url.clone()),
                replies: twitter.status.replies.unwrap_or(0),
                reposts: twitter.status.reposts.unwrap_or(0),
                likes: twitter.status.likes.unwrap_or(0),
                views: twitter.status.views.unwrap_or(0),
            }),
            title: Some(format!(
                "{} (@{})",
                &twitter.author.name, &twitter.author.screen_name
            )),
            description: Some(maintext),
            image,
            video,
            site_name: Some("X".to_string()),
            icon_url: twitter.author.avatar_url,
            colour: Some("#1DA1F2".to_string()),
        };

        metadata.truncate();

        Ok(Embed::Website(metadata))
    }

    pub async fn gifbox(view_url: &str) -> Result<Embed> {
        let api = Url::parse_with_params(
            "https://embed.gifbox.me/embed/oembed",
            &[("format", "json"), ("url", view_url)],
        )
            .map_err(|_| create_error!(ProxyError))?;

        let body = Request::new(api)
            .await?
            .response
            .text()
            .await
            .map_err(|_| create_error!(ProxyError))?;

        let oembed: GifboxOEmbed =
            serde_json::from_str(&body).map_err(|_| create_error!(ProxyError))?;

        if oembed.kind != "video" || oembed.width == 0 || oembed.height == 0 {
            return Err(create_error!(ProxyError));
        }

        let src = {
            let fragment = Html::parse_fragment(&oembed.html);
            let selector =
                Selector::parse("video source").map_err(|_| create_error!(ProxyError))?;
            fragment
                .select(&selector)
                .next()
                .and_then(|el| el.value().attr("src"))
                .and_then(|s| Url::parse(s).ok())
                .filter(|u| u.scheme() == "https")
                .ok_or_else(|| create_error!(ProxyError))?
        };

        let mut metadata = WebsiteMetadata {
            url: Some(view_url.to_owned()),
            original_url: Some(view_url.to_owned()),
            special: Some(Special::Gifbox {
                poster_url: oembed.thumbnail_url,
            }),
            title: oembed.title,
            description: None,
            image: None,
            video: Some(Video {
                url: src.to_string(),
                width: oembed.width,
                height: oembed.height,
            }),
            site_name: Some("Gifbox".to_owned()),
            icon_url: None,
            colour: None,
        };

        metadata.truncate();
        Ok(Embed::Website(metadata))
    }

    pub async fn instagram(original_url: &str, path: &str, proxy_base: &str) -> Result<Embed> {
        let proxy_base = proxy_base.trim_end_matches('/');
        let path = path.trim_start_matches('/');
        let proxy_url = format!("{proxy_base}/{path}");

        let request = Request::new_from_str(&proxy_url).await?;
        if request.mime.subtype() != mime::HTML {
            return Ok(Embed::None);
        }

        let bytes = read_body_limited(request.response, MAX_TEXT_BYTES).await?;
        let text = String::from_utf8_lossy(&bytes);

        let Some(mut metadata) =
            crate::website_embed::create_website_embed(&proxy_url, &text).await
        else {
            return Ok(Embed::None);
        };

        let proxy_host = Url::parse(proxy_base)
            .ok()
            .and_then(|u| u.host_str().map(str::to_owned));
        let canonical_url = format!("https://www.instagram.com/{path}");
        metadata.original_url = Some(original_url.to_owned());
        metadata.site_name = Some("Instagram".to_string());
        if metadata.url.as_deref().is_none_or(|u| {
            Url::parse(u)
                .ok()
                .and_then(|parsed| {
                    let host = parsed.host_str()?.trim_start_matches("www.");
                    let proxy = proxy_host.as_deref()?.trim_start_matches("www.");
                    Some(host.eq_ignore_ascii_case(proxy))
                })
                .unwrap_or(true)
        }) {
            metadata.url = Some(canonical_url);
        }
        metadata.truncate();

        Ok(Embed::Website(metadata))
    }

    pub async fn reddit(original_url: &str, path: &str) -> Result<Embed> {
        let json_url = format!(
            "https://old.reddit.com/{}/.json?raw_json=1&limit=0",
            path.trim_matches('/')
        );

        let request = Request::new_from_str(&json_url).await?;
        if request.mime.subtype() != mime::JSON {
            return Err(create_error!(ProxyError));
        }

        let body = read_body_limited(request.response, MAX_TEXT_BYTES).await?;

        let listings: Vec<serde_json::Value> =
            serde_json::from_slice(&body).map_err(|_| create_error!(ProxyError))?;

        let first_listing: RedditListing = listings
            .into_iter()
            .next()
            .ok_or_else(|| create_error!(ProxyError))
            .and_then(|v| serde_json::from_value(v).map_err(|_| create_error!(ProxyError)))?;

        let post = first_listing
            .data
            .children
            .into_iter()
            .next()
            .map(|child| child.data)
            .ok_or_else(|| create_error!(ProxyError))?;

        let hide_media = post.over_18
            || post.spoiler
            || post
                .crosspost_parent_list
                .first()
                .is_some_and(|parent| parent.over_18 || parent.spoiler);

        let (image, video) = if hide_media {
            (None, None)
        } else {
            extract_reddit_media(&post)
                .or_else(|| post.crosspost_parent_list.first().and_then(extract_reddit_media))
                .unwrap_or((None, None))
        };

        let mut stats = Vec::new();
        if let Some(score) = post.score {
            stats.push(format!("⬆ {score}"));
        }
        if let Some(comments) = post.num_comments {
            stats.push(format!("💬 {comments}"));
        }
        if let Some(author) = post.author.as_deref()
            && !author.is_empty()
            && author != "[deleted]"
        {
            stats.push(format!("u/{author}"));
        }
        let stats_line = stats.join(" · ");

        let selftext = post.selftext.trim();
        let description = match (selftext.is_empty(), stats_line.is_empty()) {
            (true, true) => None,
            (true, false) => Some(stats_line),
            (false, true) => Some(selftext.to_owned()),
            (false, false) => {
                // Keep room for the stats footer within WebsiteMetadata::truncate()'s 1000-byte limit
                let max_body = 1000usize.saturating_sub(stats_line.len() + 5);
                let body = if selftext.len() > max_body {
                    let mut end = max_body;
                    while !selftext.is_char_boundary(end) {
                        end -= 1;
                    }
                    format!("{}…", &selftext[..end])
                } else {
                    selftext.to_owned()
                };
                Some(format!("{body}\n\n{stats_line}"))
            }
        };

        let canonical_url = post
            .permalink
            .as_deref()
            .map(|p| format!("https://www.reddit.com{p}"))
            .unwrap_or_else(|| original_url.to_owned());

        let mut metadata = WebsiteMetadata {
            url: Some(canonical_url),
            original_url: Some(original_url.to_owned()),
            special: None,
            title: Some(post.title),
            description,
            image,
            video,
            site_name: post
                .subreddit_name_prefixed
                .or_else(|| Some("Reddit".to_string())),
            icon_url: Some(
                "https://www.redditstatic.com/desktop2x/img/favicon/android-icon-192x192.png"
                    .to_string(),
            ),
            colour: Some("#FF4500".to_string()),
        };

        metadata.truncate();
        Ok(Embed::Website(metadata))
    }
}

fn is_https_url(url: &str) -> bool {
    Url::parse(url).is_ok_and(|u| u.scheme() == "https")
}

fn extract_reddit_media(post: &RedditPost) -> Option<(Option<Image>, Option<Video>)> {
    if let Some(video) = post
        .secure_media
        .as_ref()
        .or(post.media.as_ref())
        .and_then(|m| m.reddit_video.as_ref())
        && let Some(url) = video.fallback_url.as_ref()
        && is_https_url(url)
        && let (Some(width), Some(height)) = (video.width, video.height)
        && width > 0
        && height > 0
    {
        return Some((
            None,
            Some(Video {
                url: url.clone(),
                width,
                height,
            }),
        ));
    }

    if let Some(gallery) = post.gallery_data.as_ref()
        && let Some(metadata) = post.media_metadata.as_ref()
    {
        let image = gallery.items.iter().find_map(|item| {
            let source = metadata.get(&item.media_id)?.s.as_ref()?;
            let (url, animated) = if let Some(gif) = source.gif.as_ref() {
                (gif, true)
            } else {
                (source.u.as_ref()?, false)
            };

            let (width, height) = (source.x?, source.y?);
            if !is_https_url(url) || width == 0 || height == 0 {
                return None;
            }

            Some(Image {
                url: url.clone(),
                width,
                height,
                size: revolt_models::v0::ImageSize::Large,
                animated,
            })
        });

        if let Some(image) = image {
            return Some((Some(image), None));
        }
    }

    if let Some(source) = post
        .preview
        .as_ref()
        .and_then(|p| p.images.first())
        .and_then(|img| img.source.as_ref())
        && is_https_url(&source.url)
        && source.width > 0
        && source.height > 0
    {
        return Some((
            Some(Image {
                url: source.url.clone(),
                width: source.width,
                height: source.height,
                size: revolt_models::v0::ImageSize::Large,
                animated: false,
            }),
            None,
        ));
    }

    None
}
