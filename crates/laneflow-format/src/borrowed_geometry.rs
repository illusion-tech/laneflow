//! 借道几何结果的无分配读回。只读视图不授予安装能力。
//! 见借道设计 §8.5。制品来源的真实性由持有独立期望值的宿主管线保证。

use crate::{FormatLimits, ValueCheckedObjectView};
use laneflow_static_contract::{
    BorrowedSteering, ExactByteLength, LaneEdgeId, PassageCoverage, PassageOrigin, Sha256Digest,
    StableId128,
};
use sha2::{Digest, Sha256};

/// 与 LFRE 中的工具名称及 LFCA 中的编译来源相同。
pub const TOOL: &str = "laneflow-borrowed-right";
/// 本版验证相连路口、独立走廊及按区划分的同门普通流。
pub const RULE: u32 = 12;
/// 文件域及编码版本。随记录一同参加宿主可独立重算的制品摘要。
pub const PREFIX: &[u8; 6] = b"LFBG\x01\x00";
/// 单个几何结果的字节上限，调用方可进一步收紧。
pub const MAX_BYTES: usize = 1 << 20;
/// 首版编制器允许的最大机动数。
pub const MAX_PATHS: usize = 32;
/// 单边的稳定标识、起点和行程比。
pub const EDGE_BYTES: usize = 16 + 8 + 4;

/// 单个制品的精确身份。待验数据不能给自己提供独立期望值。
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct Identity {
    /// 精确字节数。
    pub length: ExactByteLength,
    /// 整份文件的标准制品摘要。
    pub digest: Sha256Digest,
}

impl Identity {
    /// 发布时在最终字节上取值，供宿主与资产键一起保存。
    #[must_use]
    pub fn of(bytes: &[u8]) -> Self {
        Self {
            length: ExactByteLength::new(bytes.len() as u64),
            digest: Sha256Digest::from_bytes(Sha256::digest(bytes).into()),
        }
    }
}

/// 按加载顺序报告首个拒绝原因。
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum Error {
    /// 记录超出预算。
    Budget,
    /// 资产目录的期望值或 LFCA 对应关系不符。
    Identity,
    /// 魔数、格式、工具或规则版本不支持。
    Version,
    /// 路线、边、转向或站位编码无效。
    Path,
    /// 路径对次序、覆盖或分离标志无效。
    Pair,
    /// 字段截断或存在多余字节。
    Length,
}

/// 对应一个机动的工具结果。内部边与前后延续均按行驶方向排列。
pub struct Path<'a> {
    /// 转向起点下界。
    pub start_mm: i64,
    /// 后轴回正点上界。
    pub unwind_mm: i64,
    /// 出口边起点。
    pub exit_mm: i64,
    /// 最后一条延续边终点。
    pub end_mm: i64,
    /// 普通路径没有借道转向条件。
    pub steering: Option<BorrowedSteering>,
    edges: &'a [u8],
}

impl Path<'_> {
    /// 逐边读出稳定标识、从门量起的起点和行程比上界。
    pub fn edges(&self) -> impl ExactSizeIterator<Item = (LaneEdgeId, i64, u32)> + '_ {
        self.edges.as_chunks::<EDGE_BYTES>().0.iter().map(|bytes| {
            let mut r = Reader(bytes);
            let id = StableId128::from_bytes(r.take().expect("已检查完整边记录"));
            (
                LaneEdgeId::from_untyped(id),
                r.i64().expect("已检查起点"),
                r.u32().expect("已检查行程比"),
            )
        })
    }
}

/// 无序路径对的两侧以编制下标升序排列。
pub struct Pair {
    /// 编制下标。
    pub paths: [usize; 2],
    /// 各侧受保护的矩形族。
    pub coverage: [PassageCoverage; 2],
    /// 已排除位置的分离下界。
    pub separation_um: Option<u64>,
    /// 是否要求跟车净距。
    pub following: bool,
    /// 两个车头下界和两个车尾闭上界。
    pub contacts: Option<[[i64; 2]; 2]>,
}

/// 已完成边界和顺序检查的记录。静态层仍需与真实机动和通行段逐项比对。
pub struct View<'a> {
    network: Identity,
    paths: &'a [u8],
    pairs: &'a [u8],
}

impl<'a> View<'a> {
    /// 从独立资产清单核对记录，整份预检成功后才能借出行。
    ///
    /// # Errors
    /// 拒绝超限、身份不符、未知编码、字段缺失、路径对不完整或尾随数据。
    pub fn check(bytes: &'a [u8], expected: Identity, limit: usize) -> Result<Self, Error> {
        if bytes.len() > limit.min(MAX_BYTES) {
            return Err(Error::Budget);
        }
        if expected.length.get() != bytes.len() as u64 || expected != Identity::of(bytes) {
            return Err(Error::Identity);
        }
        let mut r = Reader(bytes);
        if &r.take::<6>()? != PREFIX || r.u32()? != RULE {
            return Err(Error::Version);
        }
        let network = Identity {
            length: ExactByteLength::new(r.u64()?),
            digest: Sha256Digest::from_bytes(r.take()?),
        };
        let n = usize::from(r.byte()?);
        if !(1..=MAX_PATHS).contains(&n) {
            return Err(Error::Path);
        }
        let start = r.0;
        let mut turns = [false; MAX_PATHS];
        for turn in &mut turns[..n] {
            *turn = r.path()?.steering.is_some();
        }
        if !turns[..n].contains(&true) {
            return Err(Error::Path);
        }
        let pairs = r.0;
        for (i, &borrowed) in turns[..n].iter().enumerate() {
            for j in i + usize::from(!borrowed)..n {
                if r.pair()?.paths != [i, j] {
                    return Err(Error::Pair);
                }
            }
        }
        if !r.0.is_empty() {
            return Err(Error::Length);
        }
        Ok(Self {
            network,
            paths: &start[..start.len() - pairs.len()],
            pairs,
        })
    }

    /// 结果指向的精确 LFCA。
    #[must_use]
    pub const fn network(&self) -> Identity {
        self.network
    }

    /// 取出与几何结果对应的 LFCA 只读值域视图及来源集合承诺。
    ///
    /// # Errors
    /// 资产清单、记录内绑定、实际 LFCA、编制工具或值域不符时拒绝。
    pub fn inspect_network<'b>(
        &self,
        bytes: &'b [u8],
        expected: Identity,
        limits: FormatLimits,
    ) -> Result<(ValueCheckedObjectView<'b>, Sha256Digest), Error> {
        if bytes.len() as u64 > limits.max_object_bytes() {
            return Err(Error::Budget);
        }
        if self.network != expected
            || expected.length.get() != bytes.len() as u64
            || expected != Identity::of(bytes)
        {
            return Err(Error::Identity);
        }
        let view = crate::inspect_borrowed_turns(bytes, limits).map_err(|_| Error::Path)?;
        let source = validate_collection(view)?;
        Ok((view, source))
    }

    /// 借出已检查的机动。
    pub fn paths(&self) -> impl Iterator<Item = Path<'a>> + '_ {
        let mut r = Reader(self.paths);
        core::iter::from_fn(move || (!r.0.is_empty()).then(|| r.path().expect("机动已逐项检查")))
    }

    /// 借出已检查的完整路径对。
    pub fn pairs(&self) -> impl Iterator<Item = Pair> + '_ {
        let mut r = Reader(self.pairs);
        core::iter::from_fn(move || (!r.0.is_empty()).then(|| r.pair().expect("路径对已逐项检查")))
    }
}

/// 检查 LFCA 中的工具名称与来源集合版本并取得来源承诺。
///
/// # Errors
/// 不能识别工具或来源时拒绝。
pub fn validate_collection(view: ValueCheckedObjectView<'_>) -> Result<Sha256Digest, Error> {
    crate::post_emission::borrowed_collection(view).map_err(|_| Error::Version)
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N], Error> {
        let (field, rest) = self.0.split_first_chunk::<N>().ok_or(Error::Length)?;
        self.0 = rest;
        Ok(*field)
    }
    fn byte(&mut self) -> Result<u8, Error> {
        Ok(self.take::<1>()?[0])
    }
    fn u32(&mut self) -> Result<u32, Error> {
        Ok(u32::from_le_bytes(self.take()?))
    }
    fn u64(&mut self) -> Result<u64, Error> {
        Ok(u64::from_le_bytes(self.take()?))
    }
    fn i64(&mut self) -> Result<i64, Error> {
        Ok(i64::from_le_bytes(self.take()?))
    }

    fn path(&mut self) -> Result<Path<'a>, Error> {
        let start_mm = self.i64()?;
        let unwind_mm = self.i64()?;
        let exit_mm = self.i64()?;
        let steering = match self.byte()? {
            0 => None,
            1 => {
                let turn = BorrowedSteering {
                    minimum_rear_radius_m: f64::from_le_bytes(self.take()?),
                    maximum_curvature_rate_per_m2: f64::from_le_bytes(self.take()?),
                    verified_speed_mm_s: self.u32()?,
                };
                turn.validate().map_err(|_| Error::Path)?;
                Some(turn)
            }
            _ => return Err(Error::Path),
        };
        let count = usize::try_from(self.u32()?).map_err(|_| Error::Length)?;
        let len = count.checked_mul(EDGE_BYTES).ok_or(Error::Length)?;
        let (edges, rest) = self.0.split_at_checked(len).ok_or(Error::Length)?;
        self.0 = rest;
        let end_mm = self.i64()?;
        let path = Path {
            start_mm,
            unwind_mm,
            exit_mm,
            end_mm,
            steering,
            edges,
        };
        if count < 2 || start_mm > unwind_mm || exit_mm < 0 || end_mm <= exit_mm {
            return Err(Error::Path);
        }
        let mut previous = None;
        for (_, station, ratio) in path.edges() {
            if ratio == 0 || station >= end_mm || previous.is_some_and(|s| s >= station) {
                return Err(Error::Path);
            }
            previous = Some(station);
        }
        Ok(path)
    }

    fn coverage(&mut self) -> Result<PassageCoverage, Error> {
        let width_mm = self.u32()?;
        let front_mm = [self.u32()?, self.u32()?];
        let rear_mm = [self.u32()?, self.u32()?];
        if width_mm == 0 || front_mm[0] == 0 || front_mm[0] > front_mm[1] || rear_mm[0] > rear_mm[1]
        {
            return Err(Error::Pair);
        }
        Ok(PassageCoverage {
            width_mm,
            front_mm,
            rear_mm,
            origin: PassageOrigin::Tool,
        })
    }

    fn pair(&mut self) -> Result<Pair, Error> {
        let paths = [usize::from(self.byte()?), usize::from(self.byte()?)];
        let coverage = [self.coverage()?, self.coverage()?];
        let flags = self.byte()?;
        if flags & !7 != 0 {
            return Err(Error::Pair);
        }
        let separation_um = (flags & 2 != 0).then(|| self.u64()).transpose()?;
        if separation_um == Some(0) {
            return Err(Error::Pair);
        }
        let contacts = if flags & 4 != 0 {
            Some([[self.i64()?, self.i64()?], [self.i64()?, self.i64()?]])
        } else {
            None
        };
        Ok(Pair {
            paths,
            coverage,
            separation_um,
            following: flags & 1 != 0,
            contacts,
        })
    }
}
