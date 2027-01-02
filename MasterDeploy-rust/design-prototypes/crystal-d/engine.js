import * as T from 'three';
import fragmentShader from './crystal.glsl';
// Precompute three independent signed distances for the glass, the folded lip and the prompt.
// Sampling the actual SVG avoids flattening the terminal together with the water.
function contours(size=1024){
 const c=document.createElement('canvas'); c.width=c.height=size;
 const ctx=c.getContext('2d',{willReadFrequently:true});
 const data=new Uint16Array(size*size*4);
 ctx.scale(size/88,size/88);ctx.translate(12,12);
 const paths=LOGO.map(d=>new Path2D(d));
 for(let channel=0;channel<3;channel++){
   ctx.clearRect(-12,-12,88,88);
   if(channel===0)ctx.fill(paths[0]);
   ctx.fill(paths[Math.max(1,channel)]);
   const rgba=ctx.getImageData(0,0,size,size).data;
   const d=new Float32Array(size*size);
   for(let i=0;i<d.length;i++){
     const a=rgba[4*i+3]/255;
     d[i]=a===0||a===1?1e5:Math.abs(a-.5);
     if(((i%size)&&((rgba[i*4-1]>127)!==(a>.5)))||(i>=size&&((rgba[(i-size)*4+3]>127)!==(a>.5)))) d[i]=Math.min(d[i],.5);
   }
   // Lower envelope of parabolas, one pass per axis for Euclidean distances.
   const v=new Int32Array(size),z=new Float32Array(size+1),f=new Float32Array(size);
   for(const stride of [1,size])for(let j=0;j<size;j++){
     const start=stride===1?j*size:j;
     for(let k=0;k<size;k++){const a=d[start+k*stride];f[k]=a>500?1e7:a*a}
     let k=0;
     v[0]=0;z[0]=-Infinity;z[1]=Infinity;
     for(let q=1;q<size;q++){
       let r;
       while(true){
         const i=v[k];r=(f[q]-f[i]+q*q-i*i)/(2*(q-i));
         if(r>z[k])break;
         k--;
       }
       v[++k]=q;z[k]=r;z[k+1]=Infinity;
     }
     k=0;
     for(let q=0;q<size;q++){
       while(z[k+1]<q)k++;
       d[start+q*stride]=Math.sqrt((q-v[k])**2+f[v[k]]);
     }
   }
   // 16-bit floating point components, filtered by the GPU below.
   for(let i=0;i<d.length;i++){
     data[4*i+channel]=T.DataUtils.toHalfFloat((rgba[4*i+3]>127?1:-1)*Math.min(16,d[i]*88/size));
   }
 }
 const tex=new T.DataTexture(data,size,size,T.RGBAFormat,T.HalfFloatType);
 tex.minFilter=tex.magFilter=T.LinearFilter; tex.needsUpdate=true;
 return tex;
}
export function createCrystal(canvas, resolution=1024){
const context=canvas.getContext('webgl2',{alpha:true,premultipliedAlpha:false,antialias:false,preserveDrawingBuffer:false});
if(!context){throw Error('WebGL2 required')}
const renderer=new T.WebGLRenderer({canvas,context,alpha:true,premultipliedAlpha:false});
const scene=new T.Scene(), camera=new T.OrthographicCamera(-1,1,1,-1,0,2);
camera.position.z=1;
const uniforms={};
for(const k of ['clockTime','fill','day','idle','fail','pulse','pixel','kick','fade']) uniforms[k]={value:0};
uniforms.shape={value:contours(resolution)};
const plane=new T.Mesh(new T.PlaneGeometry(2,2),new T.ShaderMaterial({
 uniforms,fragmentShader,vertexShader:'varying vec2 point; void main(){point=position.xy*44.;gl_Position=vec4(position,1.);}',
 depthTest:false,depthWrite:false
}));
scene.add(plane);
return {
 renderer,scene,camera,uniforms,
 dispose(){
   uniforms.shape.value.dispose();
   plane.geometry.dispose();
   plane.material.dispose();
   renderer.dispose();
 }
};
}
