# 建筑建造范围（Build Radius）设计

- **日期**：2026-12-15
- **状态**：已实现（用户要求：不能全图任意建造）
- **范围**：建筑 `Place` 的距离限制；不影响 MCV 部署、单位移动/攻击

## 目标

禁止玩家在全图任意位置放置建筑；新建筑必须靠近己方已有建筑，但允许通过
“先造近处、再向外扩”的方式链式扩张。

## 规则

- 新建筑足迹与**己方任意已有建筑**足迹之间的**边到边 Chebyshev 距离**
  必须 ≤ **8 格**。
- 敌建筑不计入己方建造范围。
- 建造厂（MCV 部署产生）是第一个可用的“己方建筑”。
- MCV 部署走 `deploy` 的 `can_place`，**不受**建造范围限制（否则开局无法部署）。
- 超范围返回 `PlaceError::TooFarFromBase { at, radius }`；失败保留
  `pending_placement` 条目，可移动鼠标重试。

## 实现

- 常量 `engine::map::BUILD_RADIUS = 8`。
- 纯几何 `rects_within_radius(...)`：两个轴对齐矩形（左闭右开）的边到边
  Chebyshev 距离。
- `engine::map::in_build_radius(world, rules, player, item, at)`：遍历己方
  `ItemCategory::Building` 实体，任一足迹在半径内即可。
- `engine::economy::production::apply_place`：`can_place` 通过后追加
  `in_build_radius` 校验（权威）。
- 客户端 `input::placement_ok(map, rules, entities, owner, item, at)`：同一口径，
  红/绿预览与引擎一致（`rects_within_radius` + `BUILD_RADIUS`）。

## 版本与测试

- engine `0.27.0 → 0.28.0`（建造半径 16 → 8）；协议 / 哈希域 / `LOG_FORMAT` /
  `ruleset_hash` 不变。
- 引擎测试 `test_place_building_requires_own_building_within_radius`：
  超范围拒绝、近处成功、链式扩建、敌建筑不扩范围。
- 客户端测试 `test_placement_preview_requires_nearby_own_building`：
  己方建筑附近绿框、超范围红框、敌建筑不扩范围。
