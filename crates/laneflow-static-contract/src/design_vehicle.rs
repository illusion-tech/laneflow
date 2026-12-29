//! 道路设计车辆的规范毫米值。编译、制品核验和车辆绑定共用同一判定顺序。

/// 设计车辆的四项独立上限。总长可以小于两个纵向上限之和。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DesignVehicle {
    /// 有效全宽上限，单位毫米。
    pub width_mm: u32,
    /// 后轴到车头上限，单位毫米。
    pub front_mm: u32,
    /// 后悬上限，单位毫米。
    pub rear_mm: u32,
    /// 总长上限，单位毫米。
    pub length_mm: u32,
}

/// 全网共同下限。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VehicleMinimums {
    /// 后轴到车头下限，单位毫米。
    pub front_mm: u32,
    /// 后悬下限，单位毫米。
    pub rear_mm: u32,
}

/// 来源模块声明的道路默认值及全网下限。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NetworkVehicleDesign {
    /// 未单独声明的道路采用的设计车辆。
    pub default_vehicle: DesignVehicle,
    /// 所有道路和机动共用的下限。
    pub minimums: VehicleMinimums,
}

/// 冲突通行段的编制依据。仅凭制品中这一字段无法认证工具身份。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum PassageOrigin {
    /// 编制者明确担保。
    Author = 1,
    /// 来源中附有可重放的工具证明。
    Tool = 2,
}

/// 通行段所保护的矩形族。总长上限不参与连续接触证明。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PassageCoverage {
    /// 全宽上限，单位毫米。
    pub width_mm: u32,
    /// 后轴到车头闭区间，单位毫米。
    pub front_mm: [u32; 2],
    /// 后悬闭区间，单位毫米。
    pub rear_mm: [u32; 2],
    /// 工具证明或作者声明。
    pub origin: PassageOrigin,
}

/// 从规范车型读取的实际车体，纵向分量相加与车长一致。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VehicleDimensions {
    width_mm: u32,
    front_mm: u32,
    rear_mm: u32,
    length_mm: u32,
}

/// 尺寸检查项目，按首次失败顺序排列。
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum DimensionField {
    /// 有效车宽。
    Width,
    /// 后轴到车头。
    Front,
    /// 后悬。
    Rear,
    /// 整车总长。
    Length,
}

/// 失败的边界。
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum DimensionLimit {
    /// 低于下限。
    Minimum,
    /// 高于上限。
    Maximum,
}

/// 一项尺寸错误。两分量之和可能超过 32 位。
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct DimensionError {
    /// 失败项目。
    pub field: DimensionField,
    /// 失败方向。
    pub limit: DimensionLimit,
    /// 被核对值，单位毫米。
    pub actual_mm: u64,
    /// 要求的边界，单位毫米。
    pub bound_mm: u64,
}

/// 编制车体的一项规范毫米值及该处适用的闭区间边界。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DimensionCheck {
    /// 按绑定顺序核对的尺寸项目。
    pub field: DimensionField,
    /// 车型值。
    pub actual_mm: u32,
    /// 全网下限。车宽和总长没有独立下限。
    pub minimum_mm: Option<u32>,
    /// 该边或机动路径的最终上限。
    pub maximum_mm: u32,
}

impl DimensionCheck {
    /// 取等时符合，超限时给出方向、车型值和越过的边界。
    #[must_use]
    pub fn violation(self) -> Option<DimensionError> {
        self.validate().err()
    }

    fn validate(self) -> Result<(), DimensionError> {
        check(
            self.field,
            self.actual_mm.into(),
            self.minimum_mm.unwrap_or(0).into(),
            self.maximum_mm.into(),
        )
    }
}

fn check(field: DimensionField, actual: u64, low: u64, high: u64) -> Result<(), DimensionError> {
    let (limit, bound_mm) = if actual < low {
        (DimensionLimit::Minimum, low)
    } else if actual > high {
        (DimensionLimit::Maximum, high)
    } else {
        return Ok(());
    };
    Err(DimensionError {
        field,
        limit,
        actual_mm: actual,
        bound_mm,
    })
}

impl VehicleDimensions {
    /// 宿主提供四个独立的毫米值时，先验证车身两段之和恰好等于车长。
    ///
    /// # Errors
    /// 车宽或前伸为零，或两段的和与车长不符时，返回首个失败项目。
    pub fn from_parts(
        width_mm: u32,
        front_mm: u32,
        rear_mm: u32,
        length_mm: u32,
    ) -> Result<Self, DimensionError> {
        check(DimensionField::Width, width_mm.into(), 1, u32::MAX.into())?;
        check(DimensionField::Front, front_mm.into(), 1, u32::MAX.into())?;
        let sum = u64::from(front_mm) + u64::from(rear_mm);
        check(DimensionField::Length, length_mm.into(), sum, sum)?;
        Ok(Self {
            width_mm,
            front_mm,
            rear_mm,
            length_mm,
        })
    }

    /// 按规范毫米车长和后悬求前伸，无需再次量化。
    ///
    /// # Errors
    /// 车宽为零或后悬不小于车长时返回相应项目。
    pub fn new(width_mm: u32, length_mm: u32, rear_mm: u32) -> Result<Self, DimensionError> {
        check(DimensionField::Width, width_mm.into(), 1, u32::MAX.into())?;
        check(
            DimensionField::Length,
            length_mm.into(),
            u64::from(rear_mm) + 1,
            u32::MAX.into(),
        )?;
        Ok(Self {
            width_mm,
            length_mm,
            rear_mm,
            front_mm: length_mm - rear_mm,
        })
    }

    /// 以此车为唯一车型时的最小包络。
    #[must_use]
    pub const fn design(self) -> NetworkVehicleDesign {
        NetworkVehicleDesign {
            default_vehicle: DesignVehicle {
                width_mm: self.width_mm,
                front_mm: self.front_mm,
                rear_mm: self.rear_mm,
                length_mm: self.length_mm,
            },
            minimums: VehicleMinimums {
                front_mm: self.front_mm,
                rear_mm: self.rear_mm,
            },
        }
    }
}

impl NetworkVehicleDesign {
    /// 小客车道路的编制预设。写入来源时展开为六个数值，读取方没有缺省回退。
    pub const PASSENGER: Self = Self {
        default_vehicle: DesignVehicle {
            width_mm: 2_000,
            front_mm: 4_000,
            rear_mm: 1_500,
            length_mm: 5_000,
        },
        minimums: VehicleMinimums {
            front_mm: 1,
            rear_mm: 0,
        },
    };

    /// 编制者对默认设计车辆及全网下限作出的通行段保护声明。
    #[must_use]
    pub const fn author_coverage(self) -> PassageCoverage {
        self.default_vehicle
            .coverage(self.minimums, PassageOrigin::Author)
    }

    /// 扩展包络以覆盖另一组车型，保持总长上限独立。
    #[must_use]
    pub fn union(self, other: Self) -> Self {
        Self {
            default_vehicle: self.default_vehicle.union(other.default_vehicle),
            minimums: VehicleMinimums {
                front_mm: self.minimums.front_mm.min(other.minimums.front_mm),
                rear_mm: self.minimums.rear_mm.min(other.minimums.rear_mm),
            },
        }
    }

    /// 按声明给出的下限验证默认设计车辆。
    ///
    /// # Errors
    /// 下限无效或没有合法车体时报告首个冲突项目。
    pub fn validate(self) -> Result<(), DimensionError> {
        self.default_vehicle.validate(self.minimums)
    }
}

impl DesignVehicle {
    /// 指定项目的设计上限，单位毫米。
    #[must_use]
    pub const fn maximum_mm(self, field: DimensionField) -> u32 {
        match field {
            DimensionField::Width => self.width_mm,
            DimensionField::Front => self.front_mm,
            DimensionField::Rear => self.rear_mm,
            DimensionField::Length => self.length_mm,
        }
    }

    /// 将来源米数直接换算到整毫米。上限向下，省略的总长从两个已取整的分量求和。
    ///
    /// # Errors
    /// 非有限、负数、溢出或总长大于分量之和时拒绝。
    pub fn from_metres(
        width: f64,
        front: f64,
        rear: f64,
        length: Option<f64>,
    ) -> Result<Self, DimensionField> {
        use DimensionField as F;
        let width_mm = quantize(width, false).filter(|v| *v != 0).ok_or(F::Width)?;
        let front_mm = quantize(front, false).filter(|v| *v != 0).ok_or(F::Front)?;
        let rear_mm = quantize(rear, false).ok_or(F::Rear)?;
        let sum = u64::from(front_mm) + u64::from(rear_mm);
        let length_mm = match length {
            Some(value) => quantize(value, false)
                .filter(|v| *v > 0 && u64::from(*v) <= sum)
                .ok_or(F::Length)?,
            None => u32::try_from(sum).map_err(|_| F::Length)?,
        };
        Ok(Self {
            width_mm,
            front_mm,
            rear_mm,
            length_mm,
        })
    }

    /// 两端逐项取小，并再次约束总长。输入已按同一全网下限校验。
    #[must_use]
    pub fn intersection(self, other: Self) -> Self {
        let front_mm = self.front_mm.min(other.front_mm);
        let rear_mm = self.rear_mm.min(other.rear_mm);
        Self {
            width_mm: self.width_mm.min(other.width_mm),
            front_mm,
            rear_mm,
            length_mm: u32::try_from(
                (u64::from(front_mm) + u64::from(rear_mm))
                    .min(u64::from(self.length_mm.min(other.length_mm))),
            )
            .expect("intersection cannot exceed either length limit"),
        }
    }

    /// 经过同一内部边的机动路径逐项取大。
    #[must_use]
    pub fn union(self, other: Self) -> Self {
        Self {
            width_mm: self.width_mm.max(other.width_mm),
            front_mm: self.front_mm.max(other.front_mm),
            rear_mm: self.rear_mm.max(other.rear_mm),
            length_mm: self.length_mm.max(other.length_mm),
        }
    }

    /// 校验声明的规范范围。
    ///
    /// # Errors
    /// 返回首个违反全网下限、正值或总长关系的项目。
    pub fn validate(self, min: VehicleMinimums) -> Result<(), DimensionError> {
        use DimensionField as F;
        check(F::Width, self.width_mm.into(), 1, u32::MAX.into())?;
        check(F::Front, min.front_mm.into(), 1, self.front_mm.into())?;
        check(F::Rear, min.rear_mm.into(), 0, self.rear_mm.into())?;
        check(
            F::Length,
            self.length_mm.into(),
            u64::from(min.front_mm) + u64::from(min.rear_mm),
            u64::from(self.front_mm) + u64::from(self.rear_mm),
        )
    }

    /// 按 [`Self::admit`] 的顺序列出全部四项，含符合范围的项目。
    #[must_use]
    pub fn dimension_checks(
        self,
        min: VehicleMinimums,
        body: VehicleDimensions,
    ) -> [DimensionCheck; 4] {
        self.comparisons(min, body.design().default_vehicle)
    }

    /// 在已经验证的范围内检查实际车体，取等通过。
    ///
    /// # Errors
    /// 报告按宽、前伸、后悬、总长顺序的首项超限。
    pub fn admit(
        self,
        min: VehicleMinimums,
        body: VehicleDimensions,
    ) -> Result<(), DimensionError> {
        self.contains(min, body.design().default_vehicle)
    }

    /// 检查机动路径是否收紧了端点推出的范围。
    ///
    /// # Errors
    /// 候选声明不合法或任一项放宽时拒绝。
    pub fn check_tightening(
        self,
        min: VehicleMinimums,
        candidate: Self,
    ) -> Result<(), DimensionError> {
        candidate.validate(min)?;
        self.contains(min, candidate)
    }

    fn contains(self, min: VehicleMinimums, other: Self) -> Result<(), DimensionError> {
        // 绑定只需首项错误。解构后逐项检查，避免为遍历准备整个数组。
        let [width, front, rear, length] = self.comparisons(min, other);
        width.validate()?;
        front.validate()?;
        rear.validate()?;
        length.validate()
    }

    fn comparisons(self, min: VehicleMinimums, other: Self) -> [DimensionCheck; 4] {
        use DimensionField as F;
        // 实际车体和候选设计均已核对车宽为正，道路只提供两项纵向下限。
        let item = |field, minimum_mm| DimensionCheck {
            field,
            actual_mm: other.maximum_mm(field),
            minimum_mm,
            maximum_mm: self.maximum_mm(field),
        };
        [
            item(F::Width, None),
            item(F::Front, Some(min.front_mm)),
            item(F::Rear, Some(min.rear_mm)),
            item(F::Length, None),
        ]
    }

    /// 对整组矩形作出指定来源的保护承诺。
    #[must_use]
    pub const fn coverage(self, min: VehicleMinimums, origin: PassageOrigin) -> PassageCoverage {
        PassageCoverage {
            width_mm: self.width_mm,
            front_mm: [min.front_mm, self.front_mm],
            rear_mm: [min.rear_mm, self.rear_mm],
            origin,
        }
    }
}

impl PassageCoverage {
    /// 核对保护范围包含路径允许的全部矩形。
    ///
    /// # Errors
    /// 下限过高、上限过低或保护范围非法时返回首个项目。
    pub fn covers(self, min: VehicleMinimums, path: DesignVehicle) -> Result<(), DimensionError> {
        use DimensionField as F;
        check(F::Width, path.width_mm.into(), 1, self.width_mm.into())?;
        check(F::Front, self.front_mm[0].into(), 1, min.front_mm.into())?;
        check(
            F::Front,
            path.front_mm.into(),
            min.front_mm.into(),
            self.front_mm[1].into(),
        )?;
        check(F::Rear, self.rear_mm[0].into(), 0, min.rear_mm.into())?;
        check(
            F::Rear,
            path.rear_mm.into(),
            min.rear_mm.into(),
            self.rear_mm[1].into(),
        )
    }
}

impl VehicleMinimums {
    /// 从来源米数向上取整到毫米。
    ///
    /// # Errors
    /// 拒绝非法数值、溢出及零前伸。
    pub fn from_metres(front: f64, rear: f64) -> Result<Self, DimensionField> {
        let front_mm = quantize(front, true)
            .filter(|v| *v != 0)
            .ok_or(DimensionField::Front)?;
        let rear_mm = quantize(rear, true).ok_or(DimensionField::Rear)?;
        Ok(Self { front_mm, rear_mm })
    }
}

fn quantize(metres: f64, ceil: bool) -> Option<u32> {
    let mm = metres * 1_000.0;
    if !(0.0..(f64::from(u32::MAX) + 1.0)).contains(&mm) {
        return None;
    }
    let truncated = mm as u32;
    truncated.checked_add(u32::from(ceil && f64::from(truncated) < mm))
}

#[cfg(test)]
mod tests;
