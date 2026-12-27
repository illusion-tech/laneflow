// 最小跨语言 LFRE writer（C#）。构造固定最小模块并写出 size-prefixed bytes。
// 用途：证明非 Rust writer 产出的 bytes 能被生产 reader 接受（golden fixture）。
// 再生成步骤与钉版来源见 tools/lfre-crosslang-writer/README.md。
using System;
using System.IO;
using Google.FlatBuffers;
using LaneFlow.RoadEditing.V1;

internal static class Program
{
    // 与 Rust RoadEditingProvenance::direct 的冻结值一致
    // （crates/laneflow-compiler/src/road_editing/model.rs）。
    private static readonly byte[] InputsDigest =
    {
        0x6b, 0x27, 0xd0, 0xf7, 0x66, 0x93, 0xbc, 0xd3, 0x86, 0xac, 0x13, 0xdf, 0x72, 0x4e, 0x30, 0xf5,
        0xfb, 0x5a, 0xd3, 0xb9, 0xa1, 0x52, 0xa5, 0xe1, 0xf8, 0x8d, 0xe1, 0xa6, 0x24, 0xce, 0xa8, 0xaa,
    };

    private static readonly byte[] FrontendOptionsDigest =
    {
        0xb1, 0x62, 0x1e, 0x4a, 0x2d, 0xb8, 0xd7, 0x17, 0xb6, 0x50, 0x6b, 0x0a, 0xfb, 0x6f, 0xef, 0x5b,
        0xd4, 0xd5, 0x15, 0x6e, 0xcf, 0xe8, 0x87, 0xc5, 0xab, 0xf3, 0x6d, 0x08, 0x86, 0x9c, 0x78, 0x92,
    };

    private static int Main(string[] args)
    {
        bool reverse = args.Length == 2 && args[1] == "--reverse";
        bool complete = args.Length == 2 && args[1] == "--complete";
        if (args.Length != 1 && !reverse && !complete)
        {
            Console.Error.WriteLine("usage: CrosslangWriter <output.lfre> [--reverse|--complete]");
            return 1;
        }

        var builder = new FlatBufferBuilder(256);

        var buildId = builder.CreateString("laneflow-road-editing-direct-v1");
        var description = builder.CreateString("cross-language writer fixture");
        Provenance.StartProvenance(builder);
        Provenance.AddKind(builder, ProvenanceKind.Direct);
        Provenance.AddGeneratorBuildId(builder, buildId);
        Provenance.AddParametersAndInputsDigest(builder, Digest256.CreateDigest256(builder, InputsDigest));
        Provenance.AddFrontendOptionsDigest(builder, Digest256.CreateDigest256(builder, FrontendOptionsDigest));
        Provenance.AddDescription(builder, description);
        var provenance = Provenance.EndProvenance(builder);

        var authoringNamespace = builder.CreateString("city");
        var documentKey = builder.CreateString("roads/crosslang-writer");
        var imports = ModuleHeader.CreateImportsVector(builder, new StringOffset[0]);
        ModuleHeader.StartModuleHeader(builder);
        ModuleHeader.AddAuthoringNamespaceId(builder, authoringNamespace);
        ModuleHeader.AddSourceDocumentKey(builder, documentKey);
        ModuleHeader.AddImports(builder, imports);
        ModuleHeader.AddProvenance(builder, provenance);
        ModuleHeader.AddDefaultVehicle(builder, DesignVehicle.CreateDesignVehicle(builder, 2450, 6800, 2200, 8400));
        ModuleHeader.AddMinimums(builder, VehicleMinimums.CreateVehicleMinimums(builder, 1600, 350));
        var header = ModuleHeader.EndModuleHeader(builder);

        var frameKey = builder.CreateString("frame");
        CanonicalFrame.StartCanonicalFrame(builder);
        CanonicalFrame.AddCanonicalFrameKey(builder, frameKey);
        var frame = CanonicalFrame.EndCanonicalFrame(builder);

        const double grade = 40.0 / 399.0;
        LineSegment.StartLineSegment(builder);
        LineSegment.AddEnd(builder, Vec3F64.CreateVec3F64(builder, 0.0, 40.0 * grade, 40.0));
        var line = LineSegment.EndLineSegment(builder);
        CurveSegment.StartCurveSegment(builder);
        CurveSegment.AddGeometryType(builder, CurveSegmentGeometry.LineSegment);
        CurveSegment.AddGeometry(builder, line.Value);
        var segment = CurveSegment.EndCurveSegment(builder);
        var spiral = ClothoidSegment.CreateClothoidSegment(builder, 16.0, 1.0 / 35.0, 0.0, grade);
        CurveSegment.StartCurveSegment(builder);
        CurveSegment.AddGeometryType(builder, CurveSegmentGeometry.ClothoidSegment);
        CurveSegment.AddGeometry(builder, spiral.Value);
        CurveSegment.AddSmoothEntry(builder, true);
        var transition = CurveSegment.EndCurveSegment(builder);

        var arc = CircularArcSegment.CreateCircularArcSegment(builder, 45.0, 35.0, grade);
        CurveSegment.StartCurveSegment(builder);
        CurveSegment.AddGeometryType(builder, CurveSegmentGeometry.CircularArcSegment);
        CurveSegment.AddGeometry(builder, arc.Value);
        var bend = CurveSegment.EndCurveSegment(builder);
        var segments = CurveProgram.CreateSegmentsVector(builder, new[] { segment, bend, transition });
        CurveProgram.StartCurveProgram(builder);
        CurveProgram.AddStart(builder, Vec3F64.CreateVec3F64(builder, 0.0, 0.0, 0.0));
        CurveProgram.AddSegments(builder, segments);
        var geometry = CurveProgram.EndCurveProgram(builder);

        var canonicalFrames = RoadEditingSource.CreateCanonicalFramesVector(builder, new[] { frame });

        // 向量必须在表构造开始前建好。
        var alignmentKey = builder.CreateString("alignment");
        var alignment = RoadAlignment.CreateRoadAlignment(builder, alignmentKey, frameKey, geometry);
        var roadKey = builder.CreateString("road");
        var sectionRef = builder.CreateString("road>section");
        var outerSection = reverse ? builder.CreateString("road>opposite") : sectionRef;
        var edges = new System.Collections.Generic.List<Offset<LaneEdge>>();
        // 可选设计车辆是内联结构体，使用逐字段写入以保留未声明状态。
        Offset<LaneEdge> AddLaneEdge(StringOffset key, double speed, VectorOffset successors)
        {
            LaneEdge.StartLaneEdge(builder);
            LaneEdge.AddLaneEdgeKey(builder, key);
            LaneEdge.AddSpeedLimitMetersPerSecond(builder, speed);
            LaneEdge.AddSuccessors(builder, successors);
            return LaneEdge.EndLaneEdge(builder);
        }

        Offset<RoadSection> AddRoadSection(StringOffset key, StringOffset kind, VectorOffset lanes,
            StringOffset road, VectorOffset extents, VectorOffset gaps)
        {
            RoadSection.StartRoadSection(builder);
            RoadSection.AddRoadSectionKey(builder, key);
            RoadSection.AddKindId(builder, kind);
            RoadSection.AddAuthoringLanes(builder, lanes);
            RoadSection.AddRoadCorridor(builder, road);
            RoadSection.AddBoundaryExtents(builder, extents);
            RoadSection.AddLaneGaps(builder, gaps);
            return RoadSection.EndRoadSection(builder);
        }

        Offset<RoadCorridor> AddRoadCorridor(StringOffset key, StringOffset alignment, double start,
            StationEndKind endKind, double end, StringOffset section, StringOffset lane, VectorOffset elements,
            CrossSectionCoverage coverage, VectorOffset extents, VectorOffset gaps)
        {
            RoadCorridor.StartRoadCorridor(builder);
            RoadCorridor.AddRoadCorridorKey(builder, key);
            RoadCorridor.AddRoadAlignmentKey(builder, alignment);
            RoadCorridor.AddStartStationMeters(builder, start);
            RoadCorridor.AddEndStationKind(builder, endKind);
            RoadCorridor.AddEndStationMeters(builder, end);
            RoadCorridor.AddReferenceSection(builder, section);
            RoadCorridor.AddReferenceLane(builder, lane);
            RoadCorridor.AddElements(builder, elements);
            RoadCorridor.AddCrossSectionCoverage(builder, coverage);
            RoadCorridor.AddBoundaryExtents(builder, extents);
            RoadCorridor.AddLaneGaps(builder, gaps);
            return RoadCorridor.EndRoadCorridor(builder);
        }

        Offset<AuthoringLane> AddLane(string key, double[] cuts, bool backward)
        {
            if (backward) Array.Reverse(cuts);
            var chain = new StringOffset[cuts.Length + 1];
            for (int i = 0; i < chain.Length; ++i)
            {
                int edgeIndex = backward ? cuts.Length - i : i;
                chain[i] = builder.CreateString($"{key}-{edgeIndex}");
                var next = i < cuts.Length
                    ? new[] { builder.CreateString($"{key}-{(backward ? edgeIndex - 1 : edgeIndex + 1)}") }
                    : Array.Empty<StringOffset>();
                var successors = LaneEdge.CreateSuccessorsVector(builder, next);
                edges.Add(AddLaneEdge(chain[i], 10.0, successors));
            }
            var edgeChain = AuthoringLane.CreateEdgeChainVector(builder, chain);
            var stations = cuts.Length == 0 ? default : AuthoringLane.CreateInteriorCutStationsMetersVector(builder,
                Array.ConvertAll(cuts, station => station * 401.0 / 399.0));
            var laneKey = builder.CreateString(key);
            AuthoringLane.StartAuthoringLane(builder);
            AuthoringLane.AddAuthoringLaneKey(builder, laneKey);
            AuthoringLane.AddEdgeChain(builder, edgeChain);
            if (cuts.Length != 0) AuthoringLane.AddInteriorCutStationsMeters(builder, stations);
            if (complete) AuthoringLane.AddSupportsWheel(builder, key == "A");
            AuthoringLane.AddDirection(builder, backward ? LaneDirection.Backward : LaneDirection.Forward);
            AuthoringLane.AddRoadSection(builder, backward ? outerSection : sectionRef);
            AuthoringLane.AddWidthProfile(builder, LinearWidthProfile.CreateLinearWidthProfile(builder, 3.5, 3.5));
            return AuthoringLane.EndAuthoringLane(builder);
        }
        var lanes = new[] { AddLane("A", complete ? new double[] {59} : new double[] {47, 59, 68}, false), AddLane("B", complete ? Array.Empty<double>() : new double[] {53, 60, 74}, reverse) };
        var laneEdges = complete ? default : RoadEditingSource.CreateLaneEdgesVector(builder, edges.ToArray());
        var laneRef = builder.CreateString("road>section>A");
        var element = CorridorElement.CreateCorridorElement(builder, CorridorElementKind.RoadSection, sectionRef);
        var members = reverse ? new[] { element, CorridorElement.CreateCorridorElement(builder, CorridorElementKind.RoadSection, outerSection) } : new[] { element };
        var elements = RoadCorridor.CreateElementsVector(builder, members);
        var emptyExtents = EmptyVector<BoundaryExtent>(builder);
        var emptyGaps = EmptyVector<LaneGap>(builder);
        var corridor = AddRoadCorridor(roadKey, alignmentKey, complete ? 53.0 * 401 / 399 : 0.0,
            complete ? StationEndKind.Finite : StationEndKind.AlignmentEnd, complete ? 63.5 * 401 / 399 : 0.0, sectionRef, laneRef, elements, complete ? CrossSectionCoverage.Complete : CrossSectionCoverage.None, emptyExtents, emptyGaps);
        var extents = emptyExtents;
        var gaps = emptyGaps;
        if (complete)
        {
            var left = BoundaryMember.CreateBoundaryMember(builder, BoundaryMemberKind.AuthoringLane, laneRef);
            var right = BoundaryMember.CreateBoundaryMember(builder, BoundaryMemberKind.AuthoringLane, builder.CreateString("road>section>B"));
            var key = builder.CreateString("paved");
            GapSupport.StartGapSupport(builder);
            GapSupport.AddLocalKey(builder, key);
            GapSupport.AddLow(builder, BoundaryStation.CreateBoundaryStation(builder, BoundaryStationKind.CorridorEndpoint, 0));
            GapSupport.AddHigh(builder, BoundaryStation.CreateBoundaryStation(builder, BoundaryStationKind.Fixed, 60.0 * 401 / 399));
            var support = LaneGap.CreateSupportVector(builder, new[] { GapSupport.EndGapSupport(builder) });
            LaneGap.StartLaneGap(builder);
            LaneGap.AddLeft(builder, left);
            LaneGap.AddRight(builder, right);
            LaneGap.AddWidth(builder, LinearWidthProfile.CreateLinearWidthProfile(builder, 0.1, 0.1));
            LaneGap.AddSupport(builder, support);
            gaps = RoadSection.CreateLaneGapsVector(builder, new[] { LaneGap.EndLaneGap(builder) });
            Offset<BoundaryExtent> Extent(string key, BoundaryExtentKind kind, BoundaryPayload type, int payload)
            {
                var name = builder.CreateString(key);
                BoundaryExtent.StartBoundaryExtent(builder);
                BoundaryExtent.AddLeft(builder, left);
                BoundaryExtent.AddRight(builder, right);
                BoundaryExtent.AddExtentKind(builder, kind);
                BoundaryExtent.AddLocalKey(builder, name);
                BoundaryExtent.AddLow(builder, BoundaryStation.CreateBoundaryStation(builder, BoundaryStationKind.CorridorEndpoint, 0));
                BoundaryExtent.AddHigh(builder, BoundaryStation.CreateBoundaryStation(builder, BoundaryStationKind.Fixed, 60.0 * 401 / 399));
                BoundaryExtent.AddPayloadType(builder, type);
                BoundaryExtent.AddPayload(builder, payload);
                return BoundaryExtent.EndBoundaryExtent(builder);
            }
            var mark = Extent("mark", BoundaryExtentKind.Rule, BoundaryPayload.CrossingRule, CrossingRule.CreateCrossingRule(builder, 3, 2).Value);
            var rail = Extent("rail", BoundaryExtentKind.Obstacle, BoundaryPayload.Guardrail, Guardrail.CreateGuardrail(builder, 2, 0, 2, 0.15, 0, 0.85, 0).Value);
            Curb.StartCurb(builder);
            Curb.AddLow(builder, CurbEnd.CreateCurbEnd(builder, 0.1, 0, 0, 0.1));
            Curb.AddHigh(builder, CurbEnd.CreateCurbEnd(builder, 0.1, 0, 0, 0.18));
            Curb.AddParameterErrorMeters(builder, 0);
            var curb = Extent("curb", BoundaryExtentKind.Obstacle, BoundaryPayload.Curb, Curb.EndCurb(builder).Value);
            extents = RoadSection.CreateBoundaryExtentsVector(builder, new[] {mark, rail, curb});
        }
        var laneRefs = RoadSection.CreateAuthoringLanesVector(builder, reverse ? new[] { laneRef } : new[] { laneRef, builder.CreateString("road>section>B") });
        var section = AddRoadSection(builder.CreateString("section"),
            builder.CreateString("motorLane"), laneRefs, roadKey, extents, gaps);

        var sections = new System.Collections.Generic.List<Offset<RoadSection>> { section };
        if (reverse) {
            var outerLane = RoadSection.CreateAuthoringLanesVector(builder, new[] { builder.CreateString("road>opposite>B") });
            sections.Add(AddRoadSection(builder.CreateString("opposite"),
                builder.CreateString("motorLane"), outerLane, roadKey, emptyExtents, emptyGaps));
        }

        var corridors = new System.Collections.Generic.List<Offset<RoadCorridor>> { corridor };
        if (complete) {
            var allLanes = new System.Collections.Generic.List<Offset<AuthoringLane>>(lanes);
            void AddApproach(string key, double start, StationEndKind endKind, double end)
            {
                var road = builder.CreateString(key);
                var sectionKey = builder.CreateString(key + ">section");
                var laneKey = builder.CreateString(key + ">section>through");
                var edgeKey = builder.CreateString(key + "-edge");
                var noSuccessors = LaneEdge.CreateSuccessorsVector(builder, Array.Empty<StringOffset>());
                edges.Add(AddLaneEdge(edgeKey, 10.0, noSuccessors));
                var edgeChain = AuthoringLane.CreateEdgeChainVector(builder, new[] { edgeKey });
                var name = builder.CreateString("through");
                AuthoringLane.StartAuthoringLane(builder);
                AuthoringLane.AddAuthoringLaneKey(builder, name);
                AuthoringLane.AddEdgeChain(builder, edgeChain);
                AuthoringLane.AddRoadSection(builder, sectionKey);
                AuthoringLane.AddWidthProfile(builder, LinearWidthProfile.CreateLinearWidthProfile(builder, 3.5, 3.5));
                AuthoringLane.AddDirection(builder, LaneDirection.Forward);
                allLanes.Add(AuthoringLane.EndAuthoringLane(builder));
                var members = RoadSection.CreateAuthoringLanesVector(builder, new[] { laneKey });
                sections.Add(AddRoadSection(builder.CreateString("section"),
                    builder.CreateString("motorLane"), members, road, emptyExtents, emptyGaps));
                var sectionElement = CorridorElement.CreateCorridorElement(builder, CorridorElementKind.RoadSection, sectionKey);
                var corridorElements = RoadCorridor.CreateElementsVector(builder, new[] { sectionElement });
                corridors.Add(AddRoadCorridor(road, alignmentKey, start, endKind, end,
                    sectionKey, laneKey, corridorElements, CrossSectionCoverage.None, emptyExtents, emptyGaps));
            }
            AddApproach("before", 0, StationEndKind.Finite, 53.0 * 401 / 399);
            AddApproach("after", 63.5 * 401 / 399, StationEndKind.AlignmentEnd, 0);
            lanes = allLanes.ToArray();
            laneEdges = RoadEditingSource.CreateLaneEdgesVector(builder, edges.ToArray());
        }

        var roadAlignments = RoadEditingSource.CreateRoadAlignmentsVector(builder, new[] { alignment });
        var roadCorridors = RoadEditingSource.CreateRoadCorridorsVector(builder, corridors.ToArray());
        var roadSections = RoadEditingSource.CreateRoadSectionsVector(builder, sections.ToArray());
        var authoringLanes = RoadEditingSource.CreateAuthoringLanesVector(builder, lanes);
        var junctions = EmptyVector<Junction>(builder);
        var movements = EmptyVector<Movement>(builder);
        var maneuverPaths = EmptyVector<ManeuverPath>(builder);
        var maneuverGates = EmptyVector<ManeuverGate>(builder);
        var waitingZones = EmptyVector<WaitingZone>(builder);
        var stopLines = EmptyVector<StopLine>(builder);
        var signalGroups = EmptyVector<SignalGroup>(builder);
        var signalControllers = EmptyVector<SignalController>(builder);
        var signalPhases = EmptyVector<SignalPhase>(builder);
        var parkingFacilities = EmptyVector<ParkingFacility>(builder);
        var parkingSpaces = EmptyVector<ParkingSpace>(builder);
        var laneGroups = EmptyVector<LaneGroup>(builder);
        var facilityBands = EmptyVector<FacilityBand>(builder);
        var motorKey = builder.CreateString("motor");
        var carClass = ParticipantClass.CreateParticipantClass(builder, motorKey);
        var participantClasses = RoadEditingSource.CreateParticipantClassesVector(builder, new[] { carClass });
        var accessRules = EmptyVector<AccessRule>(builder);
        var iidm = IidmVehicleProfile.CreateIidmVehicleProfile(builder, 4.15, 13, 2, 1.5, 2, 3, 6);
        var carGeometry = RoadVehicleGeometry.CreateRoadVehicleGeometry(builder, 2.60, 1.501, 0, 0, 1.901, -0.2, 1.4, 0.6, 0.8, 1);
        var car = VehicleProfile.CreateVehicleProfile(builder, builder.CreateString("car"), motorKey, iidm, default, carGeometry);
        var vehicleProfiles = RoadEditingSource.CreateVehicleProfilesVector(builder, new[] { car });
        var conflictZones = EmptyVector<ConflictZone>(builder);
        var participantStreams = EmptyVector<ParticipantStream>(builder);
        var conflictZoneRegions = EmptyVector<ConflictZoneRegion>(builder);
        var rightOfWayPolicySets = EmptyVector<RightOfWayPolicySet>(builder);

        RoadEditingSource.StartRoadEditingSource(builder);
        RoadEditingSource.AddFormatVersion(builder, 11u);
        RoadEditingSource.AddModuleHeader(builder, header);
        RoadEditingSource.AddGeometryAccuracyProfile(builder, GeometryAccuracyProfile.Fine2Cm);
        RoadEditingSource.AddGeometryDirectionProfile(builder, GeometryDirectionProfile.Smooth1Deg);
        RoadEditingSource.AddRoadAlignments(builder, roadAlignments);
        RoadEditingSource.AddRoadCorridors(builder, roadCorridors);
        RoadEditingSource.AddRoadSections(builder, roadSections);
        RoadEditingSource.AddAuthoringLanes(builder, authoringLanes);
        RoadEditingSource.AddLaneEdges(builder, laneEdges);
        RoadEditingSource.AddJunctions(builder, junctions);
        RoadEditingSource.AddMovements(builder, movements);
        RoadEditingSource.AddManeuverPaths(builder, maneuverPaths);
        RoadEditingSource.AddManeuverGates(builder, maneuverGates);
        RoadEditingSource.AddWaitingZones(builder, waitingZones);
        RoadEditingSource.AddStopLines(builder, stopLines);
        RoadEditingSource.AddSignalGroups(builder, signalGroups);
        RoadEditingSource.AddSignalControllers(builder, signalControllers);
        RoadEditingSource.AddSignalPhases(builder, signalPhases);
        RoadEditingSource.AddParkingFacilities(builder, parkingFacilities);
        RoadEditingSource.AddParkingSpaces(builder, parkingSpaces);
        RoadEditingSource.AddLaneGroups(builder, laneGroups);
        RoadEditingSource.AddFacilityBands(builder, facilityBands);
        RoadEditingSource.AddParticipantClasses(builder, participantClasses);
        RoadEditingSource.AddAccessRules(builder, accessRules);
        RoadEditingSource.AddVehicleProfiles(builder, vehicleProfiles);
        RoadEditingSource.AddCanonicalFrames(builder, canonicalFrames);
        RoadEditingSource.AddConflictZones(builder, conflictZones);
        RoadEditingSource.AddParticipantStreams(builder, participantStreams);
        RoadEditingSource.AddConflictZoneRegions(builder, conflictZoneRegions);
        RoadEditingSource.AddRightOfWayPolicySets(builder, rightOfWayPolicySets);
        var root = RoadEditingSource.EndRoadEditingSource(builder);

        RoadEditingSource.FinishSizePrefixedRoadEditingSourceBuffer(builder, root);
        var bytes = builder.SizedByteArray();
        File.WriteAllBytes(args[0], bytes);
        Console.Out.WriteLine($"wrote {bytes.Length} bytes to {args[0]}");
        return 0;
    }

    private static VectorOffset EmptyVector<T>(FlatBufferBuilder builder)
        where T : struct, IFlatbufferObject
    {
        builder.StartVector(4, 0, 4);
        return builder.EndVector();
    }
}
