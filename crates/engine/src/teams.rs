//! 多席位队伍映射（比赛配置，不是每 tick 世界状态）。
//!
//! `teams[seat] = team_id`；队伍号按**首次出现顺序**重编号为连续 `0..K-1`，
//! 保证同一条 CSV/映射在任何一方解析出同一份规范形（握手逐字节可比）。
//! 空映射 = 旧式「每席一队」（FFA）；引擎构造时再按实际席位数展开。
//!
//! 确定性：只用 `Vec`/`BTree` 语义、无浮点、无墙钟。

use protocol::{PlayerId, MAX_SEATS};

/// 队伍映射（下标 = 席位号）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TeamAssignment {
    teams: Vec<PlayerId>,
}

/// 队伍映射构造/解析失败。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TeamError {
    /// 空输入（CSV 空串/空列表）不是合法映射；引擎构造时空映射另有「FFA 默认」语义。
    Empty,
    /// 席位数超过 [`MAX_SEATS`]。
    TooManySeats(usize),
    /// 映射长度与实际席位数不符。
    LengthMismatch { teams: usize, seats: usize },
    /// CSV 语法/取值非法。
    BadCsv(String),
    /// 2 席以上却只有 1 支队伍（无对手，永远无法终局）。
    SingleTeam,
}

impl std::fmt::Display for TeamError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TeamError::Empty => write!(f, "队伍映射为空"),
            TeamError::TooManySeats(n) => write!(f, "席位数 {n} 超过上限 {MAX_SEATS}"),
            TeamError::LengthMismatch { teams, seats } => {
                write!(f, "队伍映射长度 {teams} ≠ 席位数 {seats}")
            }
            TeamError::BadCsv(e) => write!(f, "队伍 CSV 非法: {e}"),
            TeamError::SingleTeam => write!(f, "至少需要 2 支队伍（否则对局无法终局）"),
        }
    }
}

impl std::error::Error for TeamError {}

impl TeamAssignment {
    /// 每席一队（FFA）：`[0,1,..,seats-1]`。
    pub fn ffa(seats: usize) -> Self {
        Self { teams: (0..seats).map(|s| s as PlayerId).collect() }
    }

    /// 从原始队伍号构造并按首次出现重编号；空/超限/非法拒绝。
    pub fn new(raw: Vec<PlayerId>) -> Result<Self, TeamError> {
        if raw.is_empty() {
            return Err(TeamError::Empty);
        }
        if raw.len() > MAX_SEATS as usize {
            return Err(TeamError::TooManySeats(raw.len()));
        }
        let mut map = std::collections::BTreeMap::<PlayerId, PlayerId>::new();
        let mut out = Vec::with_capacity(raw.len());
        for id in raw {
            let next = map.len() as PlayerId;
            let norm = *map.entry(id).or_insert(next);
            out.push(norm);
        }
        Ok(Self { teams: out })
    }

    /// 解析 `"0,1,1,1,1"`（逗号分隔，允许空白）；空串/空元素/非数字拒绝。
    pub fn from_csv(text: &str) -> Result<Self, TeamError> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Err(TeamError::Empty);
        }
        let mut raw = Vec::new();
        for part in trimmed.split(',') {
            let part = part.trim();
            if part.is_empty() {
                return Err(TeamError::BadCsv(format!("空元素: {text:?}")));
            }
            let id = part
                .parse::<PlayerId>()
                .map_err(|_| TeamError::BadCsv(format!("非数字队伍号 {part:?}")))?;
            raw.push(id);
        }
        Self::new(raw)
    }

    /// 席位 → 队伍（越界防御性回退为「自己一队」）。
    pub fn team_of(&self, seat: PlayerId) -> PlayerId {
        self.teams.get(seat as usize).copied().unwrap_or(seat)
    }

    /// 两席是否同队。
    pub fn same_team(&self, a: PlayerId, b: PlayerId) -> bool {
        self.team_of(a) == self.team_of(b)
    }

    /// 同队其他席位（升序、不含自己）。
    pub fn allies_of(&self, seat: PlayerId) -> Vec<PlayerId> {
        let team = self.team_of(seat);
        self.teams
            .iter()
            .enumerate()
            .filter(|&(i, &t)| i as PlayerId != seat && t == team)
            .map(|(i, _)| i as PlayerId)
            .collect()
    }

    /// 规范形（席位升序）。
    pub fn as_slice(&self) -> &[PlayerId] {
        &self.teams
    }

    /// 席位数。
    pub fn len(&self) -> usize {
        self.teams.len()
    }

    /// 是否空映射（引擎默认 FFA 的输入形态）。
    pub fn is_empty(&self) -> bool {
        self.teams.is_empty()
    }
}
