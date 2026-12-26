//! 一场录音唯一的一份 16k 采样：采集线程往里追加，推流（含断线补发）、识别、看门狗兜底与落盘都读这一份。
//!
//! 按定长块存放：追加只碰最后一块，不会因整段扩容而搬动已录的音频；读取每次只在锁内拷一小段，
//! 网络再慢也不挡采集线程。录音结束后各处拿到的 [`Pcm`] 只是对这些块的引用，不再拼成一整段。

use std::sync::{Arc, Mutex, MutexGuard};

use tokio::sync::watch;

/// 每块 10 秒（320 KB）。
const BLOCK_SAMPLES: usize = 160_000;

/// 只读的一段采样，由先后相接的块组成；克隆与拼接只增加引用，不复制采样。
#[derive(Clone, Default)]
pub struct Pcm {
    blocks: Vec<Arc<Vec<i16>>>,
}

impl Pcm {
    pub fn len(&self) -> usize {
        self.blocks.iter().map(|block| block.len()).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 从 `start` 起到末尾，按存放的块给出。
    pub fn chunks_from(&self, start: usize) -> Vec<&[i16]> {
        let mut skip = start;
        let mut chunks = Vec::with_capacity(self.blocks.len());
        for block in &self.blocks {
            let skipped = skip.min(block.len());
            skip -= skipped;
            if skipped < block.len() {
                chunks.push(&block[skipped..]);
            }
        }
        chunks
    }

    /// 把 `next` 接在后面。
    pub fn append(&mut self, next: Pcm) {
        self.blocks.extend(next.blocks);
    }

    /// 拷成连续的一段：识别接口要整段切片时才用。
    pub fn to_vec(&self) -> Vec<i16> {
        self.chunks_from(0).concat()
    }
}

/// 除最后一块外都是满的。
#[derive(Default)]
struct Store {
    blocks: Vec<Arc<Vec<i16>>>,
}

impl Store {
    fn len(&self) -> usize {
        self.blocks.split_last().map_or(0, |(last, full)| full.len() * BLOCK_SAMPLES + last.len())
    }

    fn append(&mut self, mut pcm: &[i16]) {
        while !pcm.is_empty() {
            if self.blocks.last().is_none_or(|block| block.len() == BLOCK_SAMPLES) {
                self.blocks.push(Arc::new(Vec::with_capacity(BLOCK_SAMPLES)));
            }
            // 最后一块已经交出去过（取消后采集线程还在冲刷尾音）：只复制这一块，交出去的那份不变
            let block = Arc::make_mut(self.blocks.last_mut().expect("上面刚保证有未满的块"));
            let (head, rest) = pcm.split_at(pcm.len().min(BLOCK_SAMPLES - block.len()));
            block.extend_from_slice(head);
            pcm = rest;
        }
    }
}

/// 采集线程手里的写入端；释放它表示收音结束。
pub struct CaptureWriter {
    store: Arc<Mutex<Store>>,
    captured: watch::Sender<usize>,
}

impl CaptureWriter {
    pub fn append(&self, pcm: &[i16]) {
        let captured = {
            let mut store = lock(&self.store);
            store.append(pcm);
            store.len()
        };
        self.captured.send_replace(captured);
    }
}

/// 读取端：克隆只增加引用，不复制采样。
#[derive(Clone)]
pub struct CapturedAudio {
    store: Arc<Mutex<Store>>,
    captured: watch::Receiver<usize>,
}

pub fn capture_channel() -> (CaptureWriter, CapturedAudio) {
    let store = Arc::new(Mutex::new(Store::default()));
    let (sender, receiver) = watch::channel(0);
    (CaptureWriter { store: store.clone(), captured: sender }, CapturedAudio { store, captured: receiver })
}

impl CapturedAudio {
    pub fn len(&self) -> usize {
        lock(&self.store).len()
    }

    /// 等到至少录了 `samples` 个采样，返回当时的总数；收音先结束了返回 `None`。可以安全取消。
    pub async fn wait_for(&mut self, samples: usize) -> Option<usize> {
        self.captured.wait_for(|captured| *captured >= samples).await.ok().map(|captured| *captured)
    }

    /// 等收音结束。可以安全取消。
    pub async fn wait_closed(&mut self) {
        while self.captured.changed().await.is_ok() {}
    }

    /// 拷出 `[start, end)`；每次加锁最多拷一块，长区间也不会让采集线程久等。
    pub fn read(&self, start: usize, end: usize) -> Vec<i16> {
        let mut samples = Vec::with_capacity(end - start);
        let mut position = start;
        while position < end {
            let from = position % BLOCK_SAMPLES;
            let to = BLOCK_SAMPLES.min(from + end - position);
            samples.extend_from_slice(&lock(&self.store).blocks[position / BLOCK_SAMPLES][from..to]);
            position += to - from;
        }
        samples
    }

    /// 到目前为止录下的全部采样。
    pub fn snapshot(&self) -> Pcm {
        Pcm { blocks: lock(&self.store).blocks.clone() }
    }
}

fn lock(store: &Mutex<Store>) -> MutexGuard<'_, Store> {
    store.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ramp(range: std::ops::Range<usize>) -> Vec<i16> {
        range.map(|i| (i % 30_011) as i16).collect()
    }

    #[test]
    fn 跨块追加与读取_采样连续且总数不变() {
        let (writer, audio) = capture_channel();
        let total = BLOCK_SAMPLES * 2 + 12_345;
        let whole = ramp(0..total);
        for chunk in whole.chunks(7_001) {
            writer.append(chunk);
        }
        assert_eq!(audio.len(), total);
        assert_eq!(audio.read(0, total), whole);
        let (start, end) = (BLOCK_SAMPLES - 5, BLOCK_SAMPLES * 2 + 5);
        assert_eq!(audio.read(start, end), whole[start..end]);
        assert!(audio.read(total, total).is_empty());
        let pcm = audio.snapshot();
        assert_eq!(pcm.len(), total);
        assert_eq!(pcm.to_vec(), whole);
        assert_eq!(pcm.chunks_from(start).concat(), whole[start..]);
        assert_eq!(pcm.chunks_from(BLOCK_SAMPLES).concat(), whole[BLOCK_SAMPLES..]);
        assert!(pcm.chunks_from(total).is_empty());
    }

    #[test]
    fn 各处拿到的是同一份_之后又来的采样不影响已交出去的() {
        let (writer, audio) = capture_channel();
        writer.append(&ramp(0..BLOCK_SAMPLES + 1000));
        let first = audio.snapshot();
        let again = audio.clone().snapshot();
        assert!(first.blocks.iter().zip(&again.blocks).all(|(a, b)| Arc::ptr_eq(a, b)));
        writer.append(&ramp(BLOCK_SAMPLES + 1000..BLOCK_SAMPLES + 1600));
        assert_eq!(first.to_vec(), ramp(0..BLOCK_SAMPLES + 1000));
        let later = audio.snapshot();
        assert_eq!(later.to_vec(), ramp(0..BLOCK_SAMPLES + 1600));
        assert!(Arc::ptr_eq(&first.blocks[0], &later.blocks[0]), "录满的块始终共用");
    }

    #[test]
    fn 拼接两段_不复制采样() {
        let (first, second) = (capture_channel(), capture_channel());
        first.0.append(&[1, 2, 3]);
        second.0.append(&[4, 5]);
        let mut joined = first.1.snapshot();
        joined.append(second.1.snapshot());
        assert_eq!(joined.to_vec(), [1, 2, 3, 4, 5]);
        assert_eq!(joined.chunks_from(3), [&[4, 5][..]]);
        assert!(Arc::ptr_eq(&joined.blocks[1], &second.1.snapshot().blocks[0]));
    }

    #[tokio::test]
    async fn 等待采样_够数就返回_收音结束返回空() {
        let (writer, mut audio) = capture_channel();
        writer.append(&[0; 320]);
        assert_eq!(audio.wait_for(1).await, Some(320));
        let mut waiting = audio.clone();
        let more = tokio::spawn(async move { waiting.wait_for(321).await });
        writer.append(&[0; 320]);
        assert_eq!(more.await.unwrap(), Some(640));
        drop(writer);
        assert_eq!(audio.wait_for(640).await, Some(640), "结束前录到的仍要读完");
        assert_eq!(audio.wait_for(641).await, None);
        audio.wait_closed().await;
    }
}
