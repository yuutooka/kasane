//! 再翻訳: 出している訳を残したまま、同じ文を翻訳エンジンにもう一度頼む。届いた訳には、その場で替える（`replace_shown`）。
//!
//! 「レイアウトを再認識」（`ReaderMsg::Refresh`）は、画面を読み直して描き直すだけで、訳は翻訳メモリの物を使う。
//! 下訳は使わない: 出している確定の訳が、いったん下訳に戻って見える。
use super::*;

/// もう一度頼む文（役割と原文）。頼まれたあと、依頼に入れるまで覚えておく。
#[derive(Default)]
pub(super) struct Again {
    wanted: HashSet<(&'static str, String)>,
    round: u32,
}

impl Again {
    /// 頼み直す文を決める。まだ依頼に入れていない前の分は、置き換える。
    pub(super) fn ask(&mut self, texts: impl IntoIterator<Item = (&'static str, String)>) {
        self.round += 1;
        self.wanted = texts.into_iter().collect();
    }

    /// まだ依頼に入れていない文か
    pub(super) fn wants(&self, role: &str, text: &str) -> bool {
        self.wanted.iter().any(|(r, t)| *r == role && t == text)
    }

    /// 画面から消えた文は頼まない
    fn keep(&mut self, shown: impl Fn(&str, &str) -> bool) {
        self.wanted.retain(|(role, text)| shown(role, text));
    }

    /// 依頼に入れた文の番号。もう一度は頼まない（失敗しても、出している訳が残る）
    pub(super) fn sent(&mut self, ids: &IdMap) -> HashSet<u32> {
        ids.iter().filter(|(_, asked)| self.wanted.remove(*asked)).map(|(id, _)| *id).collect()
    }

    /// 何回目の頼み直しか（`Request::again`）
    pub(super) fn round(&self) -> u32 {
        self.round
    }
}

impl Reader {
    /// 再翻訳: いま訳を出している文と、描けなかった訳の文を、もう一度頼む（頼むのは、次の `draw` の終わり）。
    /// 翻訳器に頼まずに決まる訳（`fixed_label`）と、いま訳している文は除く。
    pub(super) fn retranslate(&mut self) {
        let shown = self.map.placements.iter().map(|s| (s.role, s.text.clone()));
        let painting = self.tickets.iter().filter(|t| t.is_block()).map(|t| (t.role, t.text.clone()));
        let missed = self.map.fresh.iter().filter(|(k, _)| self.map.gave_up(*k)).map(|(_, b)| (b.role, b.text.clone()));
        let texts: HashSet<_> = shown
            .chain(painting)
            .chain(missed)
            .filter(|(role, text)| fixed_label(text, self.source_for(text)).is_none() && !self.asking(role, text))
            .collect();
        println!("[{}] {} 件を訳し直します", self.process, texts.len());
        self.again.ask(texts);
        self.backoff_until = None;
    }

    /// もう一度頼む文のうち、いま画面にある物。
    pub(super) fn again_blocks(&mut self) -> Vec<UiaBlock> {
        let here = self.map.placements.iter().map(|s| &s.block).chain(self.map.fresh.iter().map(|(_, b)| b));
        let blocks: Vec<UiaBlock> = here.filter(|b| self.again.wants(b.role, &b.text)).cloned().collect();
        let tickets = &self.tickets;
        self.again.keep(|role, text| {
            blocks.iter().any(|b| b.role == role && b.text == text)
                || tickets.iter().any(|t| t.role == role && t.text == text)
        });
        blocks.into_iter().filter(|b| !self.asking(b.role, &b.text)).collect()
    }

    /// 訳を出したまま、もう一度訳してもらっている欠片と、頼んだ時刻
    pub(super) fn asked_again(&self) -> HashMap<PieceId, Instant> {
        let asked_at = |s: &Placement| self.inflight.iter().find(|f| f.asks_again(s.role, &s.text)).map(|f| f.asked_at);
        self.map.placements.iter().filter_map(|s| Some((s.piece, asked_at(s)?))).collect()
    }

    /// 待ちの印を重ねる訳の番号と、印の範囲（その訳の絵の左上から）。訳を出していない文（吹き出しも）は、`rel`（原文の
    /// 範囲。窓の枠からの相対）に出す
    pub(super) fn mark_at(&self, key: PieceId, rel: Rect) -> (Option<u64>, Rect) {
        let shown = self.map.placements.iter().find(|s| s.piece == key && !s.note);
        shown.map_or((None, rel), |s| (Some(s.id), relative(s.footprint, s.region)))
    }
}

impl Inflight {
    /// 文 `text` を、再翻訳で頼んでいるか（初めて頼んだ文や、下訳を出して確定の訳を待つ文は、そうではない）
    fn asks_again(&self, role: &str, text: &str) -> bool {
        self.again.iter().filter_map(|id| self.ids.get(id)).any(|(r, t)| *r == role && t == text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(list: &[&str]) -> Vec<(&'static str, String)> {
        list.iter().map(|t| ("text", t.to_string())).collect()
    }

    #[test]
    fn a_text_goes_into_only_one_request() {
        let mut again = Again::default();
        assert!(!again.wants("text", "Open the map"));
        again.ask(texts(&["Open the map", "Rest here"]));
        assert!(again.wants("text", "Open the map") && !again.wants("button", "Open the map"));
        let ids: IdMap = [(1, ("text", "New line".to_string())), (2, ("text", "Open the map".to_string()))].into();
        assert_eq!(again.sent(&ids), HashSet::from([2]), "頼み直した文だけ");
        assert!(!again.wants("text", "Open the map") && again.wants("text", "Rest here"));
        assert!(again.sent(&ids).is_empty());
    }

    #[test]
    fn a_text_that_left_the_screen_is_not_asked() {
        let mut again = Again::default();
        again.ask(texts(&["Open the map", "Rest here"]));
        again.keep(|_, text| text == "Rest here");
        assert!(!again.wants("text", "Open the map") && again.wants("text", "Rest here"));
    }

    #[test]
    fn every_press_is_counted() {
        let mut again = Again::default();
        assert_eq!(again.round(), 0);
        again.ask(texts(&["Open the map"]));
        again.ask(texts(&["Rest here"]));
        assert_eq!(again.round(), 2);
        assert!(!again.wants("text", "Open the map"), "あとから押した方だけを頼む");
    }

    /// 低遅延では、下訳を出したまま確定の訳を待つ。その文には、待ちの印を出さない
    #[test]
    fn a_draft_waiting_for_its_final_is_not_asked_again() {
        let asked = Inflight {
            gen: 1,
            ids: [(1, ("text", "New line".to_string())), (2, ("text", "Open the map".to_string()))].into(),
            asked_at: Instant::now(),
            finals: HashSet::new(),
            again: HashSet::from([2]),
            engine: "mock",
            source: crate::lang::Source::En,
        };
        assert!(asked.asks_again("text", "Open the map"));
        assert!(!asked.asks_again("text", "New line"));
    }
}
