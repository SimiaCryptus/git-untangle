/**
 * 3D Workbench Model — Git Untangle
 * A 3D branching Git DAG loom / commit railway: polished slate bed with
 * parallel branch rails, glowing commit spheres joined by smooth curved
 * branch/merge tubes, and a brass alignment caliper gliding along the DAG.
 */
export default function createModel(THREE, opts = {}) {
  const accent = opts.accent ?? 0xa78bfa;
  const group = new THREE.Group();
  group.name = 'GitUntangleModel';

  const baseMat = new THREE.MeshStandardMaterial({
    color: 0x1a2030,
    metalness: 0.6,
    roughness: 0.36,
  });
  const railMat = new THREE.MeshStandardMaterial({
    color: 0x94a3b8,
    metalness: 0.82,
    roughness: 0.25,
  });
  const brassMat = new THREE.MeshStandardMaterial({
    color: 0xdca84e,
    metalness: 0.85,
    roughness: 0.22,
  });

  // Machined track bed
  const base = new THREE.Mesh(new THREE.BoxGeometry(1.18, 0.1, 0.82), baseMat);
  base.position.set(0, 0.05, 0);
  group.add(base);

  // Brass corner rivets
  const rivetGeo = new THREE.CylinderGeometry(0.025, 0.025, 0.03, 12);
  for (const sx of [-0.52, 0.52]) {
    for (const sz of [-0.34, 0.34]) {
      const r = new THREE.Mesh(rivetGeo, brassMat);
      r.position.set(sx, 0.11, sz);
      group.add(r);
    }
  }

  // Three parallel steel guide rails
  for (const z of [-0.24, 0, 0.24]) {
    const rail = new THREE.Mesh(new THREE.CylinderGeometry(0.012, 0.012, 1.06, 10), railMat);
    rail.rotation.z = Math.PI / 2;
    rail.position.set(0, 0.13, z);
    group.add(rail);
  }

  // Curved DAG branch splines
  const makeBranchTube = (points, color) => {
    const curve = new THREE.CatmullRomCurve3(points);
    const geo = new THREE.TubeGeometry(curve, 28, 0.018, 10, false);
    const mat = new THREE.MeshStandardMaterial({
      color,
      emissive: color,
      emissiveIntensity: 0.45,
      metalness: 0.35,
      roughness: 0.25,
    });
    const mesh = new THREE.Mesh(geo, mat);
    group.add(mesh);
    return mesh;
  };

  // Main trunk (cyan)
  makeBranchTube(
    [
      new THREE.Vector3(-0.46, 0.28, 0),
      new THREE.Vector3(-0.15, 0.32, 0),
      new THREE.Vector3(0.18, 0.3, 0),
      new THREE.Vector3(0.46, 0.28, 0),
    ],
    0x38bdf8
  );

  // Upper feature branch (accent violet)
  makeBranchTube(
    [
      new THREE.Vector3(-0.36, 0.29, 0),
      new THREE.Vector3(-0.14, 0.58, -0.22),
      new THREE.Vector3(0.16, 0.62, -0.2),
      new THREE.Vector3(0.36, 0.29, 0),
    ],
    accent
  );

  // Lower refactor branch (warm amber)
  makeBranchTube(
    [
      new THREE.Vector3(-0.22, 0.31, 0),
      new THREE.Vector3(0.0, 0.48, 0.22),
      new THREE.Vector3(0.26, 0.46, 0.18),
      new THREE.Vector3(0.42, 0.28, 0),
    ],
    0xf59e0b
  );

  // Glowing commit nodes along the DAG
  const commitSpecs = [
    { pos: [-0.46, 0.28, 0], color: 0x38bdf8 },
    { pos: [-0.22, 0.31, 0], color: 0x38bdf8 },
    { pos: [0.12, 0.31, 0], color: 0x38bdf8 },
    { pos: [0.46, 0.28, 0], color: 0x34d399 },
    { pos: [-0.14, 0.58, -0.22], color: accent },
    { pos: [0.16, 0.62, -0.2], color: accent },
    { pos: [0.0, 0.48, 0.22], color: 0xf59e0b },
    { pos: [0.26, 0.46, 0.18], color: 0xf59e0b },
  ];

  const commitNodes = commitSpecs.map((spec) => {
    const mat = new THREE.MeshStandardMaterial({
      color: spec.color,
      emissive: spec.color,
      emissiveIntensity: 0.72,
      metalness: 0.25,
      roughness: 0.18,
    });
    const sphere = new THREE.Mesh(new THREE.SphereGeometry(0.056, 16, 16), mat);
    sphere.position.set(...spec.pos);
    group.add(sphere);

    // Thin vertical pin anchoring node to the track bed
    const pinH = spec.pos[1] - 0.1;
    const pin = new THREE.Mesh(new THREE.CylinderGeometry(0.008, 0.008, pinH, 8), railMat);
    pin.position.set(spec.pos[0], 0.1 + pinH * 0.5, spec.pos[2]);
    group.add(pin);
    return sphere;
  });

  // Sweeping brass untangle gantry / comb bridge
  const gantry = new THREE.Group();
  gantry.position.set(0, 0.12, 0);
  group.add(gantry);

  const legGeo = new THREE.BoxGeometry(0.045, 0.74, 0.05);
  const legL = new THREE.Mesh(legGeo, brassMat);
  legL.position.set(0, 0.37, -0.32);
  gantry.add(legL);

  const legR = new THREE.Mesh(legGeo, brassMat);
  legR.position.set(0, 0.37, 0.32);
  gantry.add(legR);

  const topBar = new THREE.Mesh(new THREE.BoxGeometry(0.06, 0.055, 0.72), brassMat);
  topBar.position.set(0, 0.74, 0);
  gantry.add(topBar);

  // Glowing scanner laser bar under gantry
  const scanMat = new THREE.MeshStandardMaterial({
    color: 0x38bdf8,
    emissive: 0x38bdf8,
    emissiveIntensity: 0.9,
    transparent: true,
    opacity: 0.75,
  });
  const scanBeam = new THREE.Mesh(new THREE.BoxGeometry(0.015, 0.02, 0.62), scanMat);
  scanBeam.position.set(0, 0.69, 0);
  gantry.add(scanBeam);

  return {
    group,
    animate(t, _dt, state = {}) {
      const speed = state.hovered || state.selected ? 1.85 : 0.75;
      gantry.position.x = Math.sin(t * 0.9 * speed) * 0.36;

      for (let i = 0; i < commitNodes.length; i++) {
        const node = commitNodes[i];
        const dist = Math.abs(node.position.x - gantry.position.x);
        const highlight = Math.max(0, 1 - dist * 4.2);
        const scale = 1 + highlight * 0.34 + 0.06 * Math.sin(t * 2.5 + i);
        node.scale.setScalar(scale);
      }
    },
  };
}
