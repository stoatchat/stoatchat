use std::collections::HashMap;

use serde::Deserialize;

#[derive(Debug, Deserialize)]
pub struct RedditListing {
    pub data: RedditListingData,
}

#[derive(Debug, Deserialize)]
pub struct RedditListingData {
    #[serde(default)]
    pub children: Vec<RedditChild>,
}

#[derive(Debug, Deserialize)]
pub struct RedditChild {
    pub data: RedditPost,
}

#[derive(Debug, Deserialize)]
pub struct RedditPost {
    pub title: String,
    #[serde(default)]
    pub selftext: String,
    pub subreddit_name_prefixed: Option<String>,
    pub author: Option<String>,
    pub score: Option<i64>,
    pub num_comments: Option<u64>,
    pub permalink: Option<String>,
    pub preview: Option<RedditPreview>,
    pub secure_media: Option<RedditMedia>,
    pub media: Option<RedditMedia>,
    pub gallery_data: Option<RedditGalleryData>,
    pub media_metadata: Option<HashMap<String, RedditMediaMetadataItem>>,
    #[serde(default)]
    pub over_18: bool,
    #[serde(default)]
    pub spoiler: bool,
    #[serde(default)]
    pub crosspost_parent_list: Vec<RedditPost>,
}

#[derive(Debug, Deserialize)]
pub struct RedditMedia {
    pub reddit_video: Option<RedditVideo>,
}

#[derive(Debug, Deserialize)]
pub struct RedditVideo {
    pub fallback_url: Option<String>,
    pub width: Option<usize>,
    pub height: Option<usize>,
}

#[derive(Debug, Deserialize)]
pub struct RedditGalleryData {
    #[serde(default)]
    pub items: Vec<RedditGalleryItem>,
}

#[derive(Debug, Deserialize)]
pub struct RedditGalleryItem {
    pub media_id: String,
}

#[derive(Debug, Deserialize)]
pub struct RedditMediaMetadataItem {
    pub s: Option<RedditMediaMetadataSource>,
}

#[derive(Debug, Deserialize)]
pub struct RedditMediaMetadataSource {
    pub u: Option<String>,
    pub gif: Option<String>,
    pub x: Option<usize>,
    pub y: Option<usize>,
}

#[derive(Debug, Deserialize)]
pub struct RedditPreview {
    #[serde(default)]
    pub images: Vec<RedditPreviewImage>,
}

#[derive(Debug, Deserialize)]
pub struct RedditPreviewImage {
    pub source: Option<RedditImageSource>,
}

#[derive(Debug, Deserialize)]
pub struct RedditImageSource {
    pub url: String,
    pub width: usize,
    pub height: usize,
}
