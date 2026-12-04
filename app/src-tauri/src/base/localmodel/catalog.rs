//! What the app downloads — one engine and four models — with every address, size and SHA-256
//! pinned here and nowhere else.
//!
//! The engine is llama.cpp release `b12844` (MIT): its macOS arm64 build, or on Windows x64 its Vulkan
//! build, which offloads to any GPU with a Vulkan driver and runs on the CPU otherwise. The models are Google's
//! Gemma 4 QAT Q4_0 GGUFs (Apache-2.0). A model's address names a commit of its repository, so no
//! other file of the same name can come instead.

use crate::download::Pin;

const GIB: u64 = 1 << 30;

/// How the engine archive is packed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Packing {
    /// `.tar.gz` with one top folder, `dir`.
    TarGz,
    /// `.zip` with no top folder: its files go into `dir`.
    Zip,
}

/// llama.cpp's `llama-server` build.
pub struct Engine {
    pub tag: &'static str,
    /// The folder the engine lives in: the archive's one top folder (`TarGz`), or the one it is
    /// unpacked into (`Zip`).
    pub dir: &'static str,
    pub packing: Packing,
    pub binary: &'static str,
    pub url: &'static str,
    pub bytes: u64,
    pub sha256: &'static str,
    pub license: &'static str,
}

impl Engine {
    pub fn pin(&self) -> Pin<'static> {
        Pin { url: self.url, bytes: self.bytes, sha256: Some(self.sha256) }
    }
}

impl Packing {
    /// What the archive's file name ends in.
    pub fn extension(self) -> &'static str {
        match self {
            Packing::TarGz => "tar.gz",
            Packing::Zip => "zip",
        }
    }
}

#[cfg(not(windows))]
pub const ENGINE: Engine = Engine {
    tag: "b12844",
    dir: "llama-b12844",
    packing: Packing::TarGz,
    binary: "llama-server",
    url: "https://github.com/ggml-org/llama.cpp/releases/download/b12844/llama-b12844-bin-macos-arm64.tar.gz",
    bytes: 16_960_994,
    sha256: "755d6a9a449aa6463641030a78b1f2be038a02688ac343f4637188f263738cae",
    license: "MIT",
};

/// The Vulkan build: one engine for NVIDIA, AMD and Intel GPUs alike, falling back to the CPU
/// (`-ngl auto` and `--fit` are its defaults). The CUDA builds are ten times the size, and their
/// runtime is a second download.
#[cfg(windows)]
pub const ENGINE: Engine = Engine {
    tag: "b12844",
    dir: "llama-b12844",
    packing: Packing::Zip,
    binary: "llama-server.exe",
    url: "https://github.com/ggml-org/llama.cpp/releases/download/b12844/llama-b12844-bin-win-vulkan-x64.zip",
    bytes: 39_399_634,
    sha256: "d8d16d9d2ab25972aaf0f5d71303b85e834ed3f5065c0bf62a9f546ff3102285",
    license: "MIT",
};

/// One model.
#[derive(Debug, PartialEq, Eq)]
pub struct Model {
    /// The name the server is given with `--alias`, and the runner's model name.
    pub id: &'static str,
    pub label: &'static str,
    pub repo: &'static str,
    pub commit: &'static str,
    pub file: &'static str,
    pub bytes: u64,
    pub sha256: &'static str,
    /// Recommended only to a computer with at least this much RAM.
    pub min_ram: u64,
    pub ctx_size: u32,
    /// Whether it is offered the app's tools (`ManagedHttp::takes_tools`).
    pub tools: bool,
    pub license: &'static str,
}

impl Model {
    pub fn url(&self) -> String {
        format!("https://huggingface.co/{}/resolve/{}/{}", self.repo, self.commit, self.file)
    }

    /// The repository page a screen links to.
    pub fn page(&self) -> String {
        format!("https://huggingface.co/{}", self.repo)
    }
}

/// Smallest first.
pub const MODELS: &[Model] = &[
    Model {
        id: "gemma-4-e2b",
        label: "Gemma 4 E2B",
        repo: "google/gemma-4-E2B-it-qat-q4_0-gguf",
        commit: "675cff42a74c774d6cb76f76d8eacb49b48c9b93",
        file: "gemma-4-E2B_q4_0-it.gguf",
        bytes: 3_349_516_256,
        sha256: "fa401b55b07ee70a54c6dae3903c783a6e65064312529ea57175cb5f8dec6634",
        min_ram: 8 * GIB,
        ctx_size: 8192,
        tools: true,
        license: "Apache-2.0",
    },
    Model {
        id: "gemma-4-e4b",
        label: "Gemma 4 E4B",
        repo: "google/gemma-4-E4B-it-qat-q4_0-gguf",
        commit: "4b4a2c1d584be7264f87aac328a1bc739ce81b6c",
        file: "gemma-4-E4B_q4_0-it.gguf",
        bytes: 5_154_941_280,
        sha256: "676c35070db6dbe52f93e9c864ee0fba4eddea94b9c875d9cb10daff453fbaee",
        min_ram: 16 * GIB,
        ctx_size: 16384,
        tools: true,
        license: "Apache-2.0",
    },
    Model {
        id: "gemma-4-12b",
        label: "Gemma 4 12B",
        repo: "google/gemma-4-12B-it-qat-q4_0-gguf",
        commit: "29d097773436b69ff9feafd636ab4cf873786537",
        file: "gemma-4-12b-it-qat-q4_0.gguf",
        bytes: 6_975_879_296,
        sha256: "93567e57a8fe10b23569b9d9ec38cd005deedf71e29477c421a4b83f418a538b",
        min_ram: 24 * GIB,
        ctx_size: 16384,
        tools: true,
        license: "Apache-2.0",
    },
    Model {
        id: "gemma-4-26b-a4b",
        label: "Gemma 4 26B",
        repo: "google/gemma-4-26B-A4B-it-qat-q4_0-gguf",
        commit: "d1c082be9cf3c8a514acf63b8761f4b41935842e",
        file: "gemma-4-26B_q4_0-it.gguf",
        bytes: 14_439_363_584,
        sha256: "3eca3b8f6d7baf218a7dd6bba5fb59a56ee25fe2d567b6f5f589b4f697eca51d",
        min_ram: 32 * GIB,
        ctx_size: 16384,
        tools: true,
        license: "Apache-2.0",
    },
];

pub fn model(id: &str) -> Option<&'static Model> {
    MODELS.iter().find(|m| m.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex64(s: &str) -> bool {
        s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }

    fn host(url: &str) -> String {
        let url = url::Url::parse(url).unwrap();
        assert_eq!(url.scheme(), "https", "{url}");
        url.host_str().unwrap().to_string()
    }

    #[test]
    fn every_pin_is_https_on_its_host_with_a_size_and_a_sha256() {
        assert_eq!(host(ENGINE.url), "github.com");
        assert!(hex64(ENGINE.sha256) && ENGINE.bytes > 0);
        assert!(ENGINE.url.contains(ENGINE.tag) && ENGINE.dir.ends_with(ENGINE.tag));
        for m in MODELS {
            assert_eq!(host(&m.url()), "huggingface.co", "{}", m.id);
            assert_eq!(host(&m.page()), "huggingface.co", "{}", m.id);
            assert!(hex64(m.sha256) && m.commit.len() == 40 && m.bytes > 0 && m.ctx_size > 0, "{}", m.id);
            assert!(m.file.ends_with(".gguf") && !m.file.contains('/'), "{}", m.id);
        }
    }

    #[test]
    fn ids_are_unique_and_the_memory_asked_for_only_grows() {
        let mut ids: Vec<&str> = MODELS.iter().map(|m| m.id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), MODELS.len());
        assert!(MODELS.windows(2).all(|w| w[0].min_ram < w[1].min_ram));
        assert_eq!(model("gemma-4-e4b").map(|m| m.label), Some("Gemma 4 E4B"));
        assert!(model("gemma-5").is_none());
    }
}
